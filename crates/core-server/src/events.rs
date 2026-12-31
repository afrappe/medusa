use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use topology::{
    EdgeSnapshot, NodeSnapshot, NodeState, RcaReport, SpatialPosition, SuperNodeSnapshot,
};

pub const DEFAULT_EVENT_BROADCAST_CAPACITY: usize = 256;

/// Live events fanned out over the bounded broadcast channel and SSE `/api/v1/stream/deltas`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GraphDeltaEvent {
    StateDelta {
        node_id: String,
        previous_state: NodeState,
        current_state: NodeState,
        component_id: Option<String>,
        reason: Option<String>,
        summary_stats: BTreeMap<String, f64>,
        position: Option<SpatialPosition>,
    },
    TopologyUpdated {
        nodes: Vec<NodeSnapshot>,
        edges: Vec<EdgeSnapshot>,
        supernodes: Vec<SuperNodeSnapshot>,
    },
    RcaReport {
        report: RcaReport,
    },
    ResyncRequired {
        missed_events: u64,
        reason: String,
    },
}

impl GraphDeltaEvent {
    pub fn event_name(&self) -> &'static str {
        match self {
            Self::StateDelta { .. } => "state_delta",
            Self::TopologyUpdated { .. } => "topology_updated",
            Self::RcaReport { .. } => "rca_report",
            Self::ResyncRequired { .. } => "resync_required",
        }
    }
}

/// Non-blocking bounded broadcaster fanning out live topology/RCA deltas to UI SSE subscribers
/// without ever stalling gRPC ingestion.
#[derive(Clone, Debug)]
pub struct EventBroadcaster {
    tx: broadcast::Sender<GraphDeltaEvent>,
}

impl Default for EventBroadcaster {
    fn default() -> Self {
        Self::new(DEFAULT_EVENT_BROADCAST_CAPACITY)
    }
}

impl EventBroadcaster {
    pub fn new(capacity: usize) -> Self {
        let (tx, _rx) = broadcast::channel(capacity.max(1));
        Self { tx }
    }

    /// Publishes an event non-blockingly; returns the number of active subscribers notified.
    pub fn publish(&self, event: GraphDeltaEvent) -> usize {
        self.tx.send(event).unwrap_or(0)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<GraphDeltaEvent> {
        self.tx.subscribe()
    }

    pub fn subscriber_count(&self) -> usize {
        self.tx.receiver_count()
    }
}
