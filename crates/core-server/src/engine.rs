use std::sync::Arc;
use std::time::{Duration, Instant};

use proto::agent_frame::Payload as AgentPayload;
use proto::spatial_position::Coords as ProtoCoords;
use proto::{EdgeType as ProtoEdgeType, NodeState as ProtoNodeState};
use tokio::sync::{mpsc, watch, RwLock};
use tokio::task::JoinHandle;
use topology::{
    EdgeType, NodeState, RcaDebouncer, RcaReport, SpatialPosition, TopologyGraph,
    DEFAULT_DEBOUNCE_WINDOW,
};
use tracing::{debug, info, warn};

use crate::error::ServerError;
use crate::service::IngestedFrame;

pub const DEFAULT_PRUNE_INTERVAL: Duration = Duration::from_secs(10);
pub const DEFAULT_RCA_DEBOUNCE_WINDOW: Duration = DEFAULT_DEBOUNCE_WINDOW;

pub type SharedTopology = Arc<RwLock<TopologyGraph>>;

/// Handle to the running topology ingestion consumer and periodic TTL pruner tasks.
pub struct TopologyEngineHandle {
    pub topology: SharedTopology,
    shutdown_tx: Option<watch::Sender<bool>>,
    consumer_handle: JoinHandle<()>,
    pruner_handle: JoinHandle<()>,
}

impl TopologyEngineHandle {
    /// Signals graceful shutdown and awaits both the consumer and TTL pruner tasks.
    pub async fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(true);
        }
        let _ = self.consumer_handle.await;
        let _ = self.pruner_handle.await;
    }
}

/// Spawns the bounded `AgentFrame` topology consumer (with debounced RCA) and a lightweight
/// periodic `tokio` task calling `prune_expired_edges`.
pub fn spawn_topology_engine(
    ingest_rx: mpsc::Receiver<IngestedFrame>,
    debounce_window: Duration,
    prune_interval: Duration,
    rca_tx: Option<mpsc::Sender<RcaReport>>,
) -> Result<TopologyEngineHandle, ServerError> {
    spawn_topology_engine_with_graph(
        Arc::new(RwLock::new(TopologyGraph::new())),
        ingest_rx,
        debounce_window,
        prune_interval,
        rca_tx,
    )
}

/// Same as [`spawn_topology_engine`], but operates on a caller-provided [`SharedTopology`].
pub fn spawn_topology_engine_with_graph(
    topology: SharedTopology,
    mut ingest_rx: mpsc::Receiver<IngestedFrame>,
    debounce_window: Duration,
    prune_interval: Duration,
    rca_tx: Option<mpsc::Sender<RcaReport>>,
) -> Result<TopologyEngineHandle, ServerError> {
    if prune_interval.is_zero() {
        return Err(ServerError::InvalidConfig(
            "prune_interval must be greater than zero".to_owned(),
        ));
    }

    let mut debouncer = RcaDebouncer::new(debounce_window)?;
    let (shutdown_tx, consumer_shutdown) = watch::channel(false);
    let mut pruner_shutdown = shutdown_tx.subscribe();

    let pruner_topology = Arc::clone(&topology);
    let pruner_handle = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(prune_interval);
        ticker.tick().await;

        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    let removed = {
                        let mut graph = pruner_topology.write().await;
                        graph.prune_expired_edges(Instant::now())
                    };
                    if removed > 0 {
                        info!(removed, "pruned expired dynamic topology edges");
                    }
                }
                changed = pruner_shutdown.changed() => {
                    if changed.is_err() || *pruner_shutdown.borrow() {
                        debug!("topology TTL pruner shutting down");
                        break;
                    }
                }
            }
        }
    });

    let consumer_topology = Arc::clone(&topology);
    let mut consumer_shutdown = consumer_shutdown;
    let consumer_handle = tokio::spawn(async move {
        loop {
            let next_deadline = debouncer.deadline();

            tokio::select! {
                maybe_ingested = ingest_rx.recv() => {
                    match maybe_ingested {
                        Some(ingested) => {
                            process_ingested_frame(&consumer_topology, &mut debouncer, ingested, Instant::now()).await;
                        }
                        None => {
                            debug!("ingest channel closed; stopping topology consumer");
                            break;
                        }
                    }
                }
                () = sleep_until_optional(next_deadline), if next_deadline.is_some() => {
                    flush_debounced_rca(&consumer_topology, &mut debouncer, rca_tx.as_ref(), Instant::now()).await;
                }
                changed = consumer_shutdown.changed() => {
                    if changed.is_err() || *consumer_shutdown.borrow() {
                        debug!("topology consumer shutting down");
                        break;
                    }
                }
            }
        }
    });

    Ok(TopologyEngineHandle {
        topology,
        shutdown_tx: Some(shutdown_tx),
        consumer_handle,
        pruner_handle,
    })
}

async fn sleep_until_optional(deadline: Option<Instant>) {
    if let Some(target) = deadline {
        let remaining = target.saturating_duration_since(Instant::now());
        if !remaining.is_zero() {
            tokio::time::sleep(remaining).await;
        }
    }
}

async fn flush_debounced_rca(
    topology: &SharedTopology,
    debouncer: &mut RcaDebouncer,
    rca_tx: Option<&mpsc::Sender<RcaReport>>,
    now: Instant,
) {
    let report_result = {
        let mut graph = topology.write().await;
        debouncer.flush_if_ready(&mut graph, now)
    };

    match report_result {
        Ok(Some(report)) => {
            if report.is_empty() {
                info!("RCA debounce window closed: all nodes healthy");
            } else {
                warn!(
                    root_causes = ?report.root_causes,
                    suppressed_symptoms = ?report.symptoms,
                    "RCA consolidated verdict emitted"
                );
            }
            if let Some(tx) = rca_tx {
                if let Err(err) = tx.try_send(report) {
                    warn!(error = %err, "dropping RCA notification: bounded subscriber channel full or closed");
                }
            }
        }
        Ok(None) => {}
        Err(err) => {
            warn!(error = %err, "failed to flush debounced RCA transitions");
        }
    }
}

async fn process_ingested_frame(
    topology: &SharedTopology,
    debouncer: &mut RcaDebouncer,
    ingested: IngestedFrame,
    now: Instant,
) {
    let source_node_id = ingested.node_id;
    let Some(payload) = ingested.frame.payload else {
        return;
    };

    match payload {
        AgentPayload::Hello(hello) => {
            let position = hello.position.as_ref().and_then(convert_position);
            let mut graph = topology.write().await;
            if let Err(err) = graph.upsert_node(
                &source_node_id,
                Some(NodeState::Ok),
                position,
                Some(hello.labels),
                now,
            ) {
                warn!(node_id = %source_node_id, error = %err, "failed to upsert node from AgentHello");
            } else {
                info!(
                    node_id = %source_node_id,
                    nodes = graph.node_count(),
                    "registered/updated node in topology from AgentHello"
                );
            }
        }
        AgentPayload::StateDelta(delta) => {
            let target_node_id = if delta.target_node_id.is_empty() {
                source_node_id.clone()
            } else {
                delta.target_node_id
            };

            let Some(new_state) = convert_node_state(delta.current_state) else {
                warn!(
                    node_id = %target_node_id,
                    raw_state = delta.current_state,
                    "ignoring StateDelta with unspecified NodeState"
                );
                return;
            };

            let position = delta.position.as_ref().and_then(convert_position);
            {
                let mut graph = topology.write().await;
                if let Err(err) =
                    graph.set_node_state(&target_node_id, new_state, position.clone(), now)
                {
                    warn!(node_id = %target_node_id, error = %err, "failed to update node state from StateDelta");
                    return;
                }
            }

            debouncer.record_transition(&target_node_id, new_state, position, now);
            info!(
                reported_by = %source_node_id,
                target_node_id = %target_node_id,
                component_id = %delta.component_id,
                ?new_state,
                reason = %delta.reason,
                pending_transitions = debouncer.pending_len(),
                "updated node state and queued transition in RCA debounce window"
            );
        }
        AgentPayload::Discovery(discovery) => {
            let mut graph = topology.write().await;
            let mut applied = 0usize;
            for edge in discovery.edges {
                let Some(edge_type) = convert_edge_type(edge.edge_type, &edge.evidence) else {
                    warn!(
                        from = %source_node_id,
                        to = %edge.target_node_id,
                        raw_edge_type = edge.edge_type,
                        "ignoring DiscoveredEdge with unspecified EdgeType"
                    );
                    continue;
                };
                let ttl = Duration::from_secs(u64::from(edge.ttl_seconds));
                match graph.upsert_dynamic_edge_at(
                    &source_node_id,
                    &edge.target_node_id,
                    edge_type,
                    ttl,
                    edge.evidence,
                    now,
                ) {
                    Ok(_) => {
                        applied = applied.saturating_add(1);
                    }
                    Err(err) => {
                        warn!(
                            from = %source_node_id,
                            to = %edge.target_node_id,
                            error = %err,
                            "failed to upsert dynamic edge from TopologyDiscovery"
                        );
                    }
                }
            }
            debug!(
                node_id = %source_node_id,
                applied_edges = applied,
                total_edges = graph.edge_count(),
                "processed TopologyDiscovery frame"
            );
        }
        AgentPayload::Heartbeat(hb) => {
            debug!(
                node_id = %source_node_id,
                ring_buffer_usage_pct = hb.ring_buffer_usage_pct,
                dropped_low_prio_events = hb.dropped_low_prio_events,
                "processed Heartbeat frame"
            );
        }
        AgentPayload::DiagnosticResult(diag) => {
            debug!(
                node_id = %source_node_id,
                request_id = %diag.request_id,
                success = diag.success,
                "processed DiagnosticResult frame"
            );
        }
    }
}

fn convert_position(pos: &proto::SpatialPosition) -> Option<SpatialPosition> {
    match pos.coords.as_ref()? {
        ProtoCoords::Geo(geo) => Some(SpatialPosition::Geo {
            latitude: geo.latitude,
            longitude: geo.longitude,
        }),
        ProtoCoords::Canvas(canvas) => Some(SpatialPosition::Canvas {
            layer_id: canvas.layer_id.clone(),
            x: canvas.x,
            y: canvas.y,
        }),
    }
}

fn convert_node_state(raw: i32) -> Option<NodeState> {
    match ProtoNodeState::try_from(raw).ok()? {
        ProtoNodeState::Ok => Some(NodeState::Ok),
        ProtoNodeState::Degraded => Some(NodeState::Degraded),
        ProtoNodeState::Down => Some(NodeState::Down),
        ProtoNodeState::Unspecified => None,
    }
}

fn convert_edge_type(raw: i32, evidence: &str) -> Option<EdgeType> {
    match ProtoEdgeType::try_from(raw).ok()? {
        ProtoEdgeType::HardDepends => Some(EdgeType::HardDepends),
        ProtoEdgeType::SoftDepends => Some(EdgeType::SoftDepends),
        ProtoEdgeType::RoutesThrough => Some(EdgeType::RoutesThrough),
        ProtoEdgeType::RedundantGroup => {
            let group_id = if evidence.trim().is_empty() {
                "default".to_owned()
            } else {
                evidence.to_owned()
            };
            Some(EdgeType::RedundantGroup { group_id })
        }
        ProtoEdgeType::Unspecified => None,
    }
}
