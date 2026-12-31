use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::{Duration, Instant};

use proto::agent_frame::Payload as AgentPayload;
use proto::spatial_position::Coords as ProtoCoords;
use proto::{EdgeType as ProtoEdgeType, NodeState as ProtoNodeState};
use query::InvertedIndex;
use tokio::sync::{mpsc, watch, RwLock};
use tokio::task::JoinHandle;
use topology::{
    EdgeType, NodeState, RcaDebouncer, RcaReport, SpatialPosition, TopologyError, TopologyGraph,
    DEFAULT_DEBOUNCE_WINDOW,
};
use tracing::{debug, info, warn};

use crate::error::ServerError;
use crate::events::{EventBroadcaster, GraphDeltaEvent};
use crate::service::IngestedFrame;

pub const DEFAULT_PRUNE_INTERVAL: Duration = Duration::from_secs(10);
pub const DEFAULT_RCA_DEBOUNCE_WINDOW: Duration = DEFAULT_DEBOUNCE_WINDOW;

/// Combined in-memory topology graph and synchronized O(1) inverted index shared across
/// gRPC ingestion, DSL queries, and the MCP gateway under `Arc<tokio::sync::RwLock<...>>`.
#[derive(Debug, Default)]
pub struct TopologyEngine {
    pub graph: TopologyGraph,
    pub index: InvertedIndex,
}

impl TopologyEngine {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_graph(mut graph: TopologyGraph) -> Self {
        graph.refresh_condensation();
        let index = InvertedIndex::from_graph(&graph);
        Self { graph, index }
    }

    pub fn upsert_node(
        &mut self,
        node_id: &str,
        state: Option<NodeState>,
        position: Option<SpatialPosition>,
        labels: Option<HashMap<String, String>>,
        now: Instant,
    ) -> Result<(), TopologyError> {
        self.graph
            .upsert_node(node_id, state, position, labels, now)?;
        if let Some(node) = self.graph.get_node(node_id) {
            self.index
                .upsert_node(&node.node_id, node.state, Some(&node.labels));
        }
        self.graph.refresh_condensation();
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_node_state_with_stats(
        &mut self,
        node_id: &str,
        new_state: NodeState,
        position: Option<SpatialPosition>,
        component_id: Option<String>,
        reason: Option<String>,
        summary_stats: HashMap<String, f64>,
        now: Instant,
    ) -> Result<NodeState, TopologyError> {
        let prev = self.graph.set_node_state_with_stats(
            node_id,
            new_state,
            position,
            component_id,
            reason,
            summary_stats,
            now,
        )?;
        self.index.update_state(node_id, new_state);
        self.graph.refresh_condensation();
        Ok(prev)
    }

    pub fn upsert_dynamic_edge_at(
        &mut self,
        from: &str,
        to: &str,
        edge_type: EdgeType,
        ttl: Duration,
        evidence: impl Into<String>,
        now: Instant,
    ) -> Result<bool, TopologyError> {
        let changed = self
            .graph
            .upsert_dynamic_edge_at(from, to, edge_type, ttl, evidence, now)?;
        if let Some(node) = self.graph.get_node(from) {
            self.index
                .upsert_node(&node.node_id, node.state, Some(&node.labels));
        }
        if let Some(node) = self.graph.get_node(to) {
            self.index
                .upsert_node(&node.node_id, node.state, Some(&node.labels));
        }
        self.graph.refresh_condensation();
        Ok(changed)
    }

    pub fn prune_expired_edges(&mut self, now: Instant) -> usize {
        let removed = self.graph.prune_expired_edges(now);
        if removed > 0 {
            self.graph.refresh_condensation();
        }
        removed
    }
}

pub type SharedTopology = Arc<RwLock<TopologyEngine>>;

/// Handle to the running topology ingestion consumer and periodic TTL pruner tasks.
pub struct TopologyEngineHandle {
    pub topology: SharedTopology,
    pub events: EventBroadcaster,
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

/// Spawns the bounded `AgentFrame` topology consumer (with debounced RCA), live UI event
/// broadcaster, and lightweight periodic `tokio` task calling `prune_expired_edges`.
pub fn spawn_topology_engine(
    ingest_rx: mpsc::Receiver<IngestedFrame>,
    debounce_window: Duration,
    prune_interval: Duration,
    rca_tx: Option<mpsc::Sender<RcaReport>>,
) -> Result<TopologyEngineHandle, ServerError> {
    spawn_topology_engine_with_state(
        Arc::new(RwLock::new(TopologyEngine::new())),
        EventBroadcaster::default(),
        ingest_rx,
        debounce_window,
        prune_interval,
        rca_tx,
    )
}

/// Same as [`spawn_topology_engine`], but operates on caller-provided [`SharedTopology`] and [`EventBroadcaster`].
pub fn spawn_topology_engine_with_state(
    topology: SharedTopology,
    events: EventBroadcaster,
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
    let (shutdown_tx, mut consumer_shutdown) = watch::channel(false);
    let mut pruner_shutdown = shutdown_tx.subscribe();

    let pruner_topology = Arc::clone(&topology);
    let pruner_events = events.clone();
    let pruner_handle = tokio::spawn(async move {
        let mut ticker = tokio::time::interval(prune_interval);
        ticker.tick().await;

        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    let snapshot_opt = {
                        let mut state = pruner_topology.write().await;
                        let removed = state.prune_expired_edges(Instant::now());
                        if removed > 0 {
                            info!(removed, "pruned expired dynamic topology edges");
                            Some(state.graph.snapshot())
                        } else {
                            None
                        }
                    };
                    if let Some(snapshot) = snapshot_opt {
                        pruner_events.publish(GraphDeltaEvent::TopologyUpdated {
                            nodes: snapshot.nodes,
                            edges: snapshot.edges,
                            supernodes: snapshot.supernodes,
                        });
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
    let consumer_events = events.clone();
    let consumer_handle = tokio::spawn(async move {
        loop {
            let next_deadline = debouncer.deadline();

            tokio::select! {
                maybe_ingested = ingest_rx.recv() => {
                    match maybe_ingested {
                        Some(ingested) => {
                            process_ingested_frame(
                                &consumer_topology,
                                &consumer_events,
                                &mut debouncer,
                                ingested,
                                Instant::now(),
                            ).await;
                        }
                        None => {
                            debug!("ingest channel closed; stopping topology consumer");
                            break;
                        }
                    }
                }
                () = sleep_until_optional(next_deadline), if next_deadline.is_some() => {
                    flush_debounced_rca(
                        &consumer_topology,
                        &consumer_events,
                        &mut debouncer,
                        rca_tx.as_ref(),
                        Instant::now(),
                    ).await;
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
        events,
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
    events: &EventBroadcaster,
    debouncer: &mut RcaDebouncer,
    rca_tx: Option<&mpsc::Sender<RcaReport>>,
    now: Instant,
) {
    let report_result = {
        let mut state = topology.write().await;
        let res = debouncer.flush_if_ready(&mut state.graph, now);
        if res.is_ok() {
            state.graph.refresh_condensation();
            state.index = InvertedIndex::from_graph(&state.graph);
        }
        res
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
            events.publish(GraphDeltaEvent::RcaReport {
                report: report.clone(),
            });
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
    events: &EventBroadcaster,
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
            let snapshot_opt = {
                let mut state = topology.write().await;
                if let Err(err) = state.upsert_node(
                    &source_node_id,
                    Some(NodeState::Ok),
                    position,
                    Some(hello.labels),
                    now,
                ) {
                    warn!(node_id = %source_node_id, error = %err, "failed to upsert node from AgentHello");
                    None
                } else {
                    info!(
                        node_id = %source_node_id,
                        nodes = state.graph.node_count(),
                        "registered/updated node in topology from AgentHello"
                    );
                    Some(state.graph.snapshot())
                }
            };
            if let Some(snapshot) = snapshot_opt {
                events.publish(GraphDeltaEvent::TopologyUpdated {
                    nodes: snapshot.nodes,
                    edges: snapshot.edges,
                    supernodes: snapshot.supernodes,
                });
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
            let component_id = if delta.component_id.is_empty() {
                None
            } else {
                Some(delta.component_id.clone())
            };
            let reason = if delta.reason.is_empty() {
                None
            } else {
                Some(delta.reason.clone())
            };
            let ordered_stats: BTreeMap<String, f64> = delta
                .summary_stats
                .iter()
                .map(|(k, v)| (k.clone(), *v))
                .collect();

            let previous_state = {
                let mut state = topology.write().await;
                match state.set_node_state_with_stats(
                    &target_node_id,
                    new_state,
                    position.clone(),
                    component_id.clone(),
                    reason.clone(),
                    delta.summary_stats,
                    now,
                ) {
                    Ok(prev) => prev,
                    Err(err) => {
                        warn!(node_id = %target_node_id, error = %err, "failed to update node state from StateDelta");
                        return;
                    }
                }
            };

            events.publish(GraphDeltaEvent::StateDelta {
                node_id: target_node_id.clone(),
                previous_state,
                current_state: new_state,
                component_id,
                reason,
                summary_stats: ordered_stats,
                position: position.clone(),
            });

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
            let snapshot_opt = {
                let mut state = topology.write().await;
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
                    match state.upsert_dynamic_edge_at(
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
                    total_edges = state.graph.edge_count(),
                    "processed TopologyDiscovery frame"
                );
                if applied > 0 {
                    Some(state.graph.snapshot())
                } else {
                    None
                }
            };
            if let Some(snapshot) = snapshot_opt {
                events.publish(GraphDeltaEvent::TopologyUpdated {
                    nodes: snapshot.nodes,
                    edges: snapshot.edges,
                    supernodes: snapshot.supernodes,
                });
            }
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
