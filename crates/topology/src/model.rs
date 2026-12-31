use std::collections::HashMap;
use std::time::Instant;

use serde::{Deserialize, Serialize};

/// Operational state of a node in the in-memory topology graph.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum NodeState {
    #[default]
    Ok,
    Degraded,
    Down,
}

/// Unified 2D spatial coordinate compatible with `observability.v1.SpatialPosition`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SpatialPosition {
    Geo { latitude: f64, longitude: f64 },
    Canvas { layer_id: String, x: f64, y: f64 },
}

/// Vertex payload stored inside `petgraph::stable_graph::StableDiGraph`.
#[derive(Clone, Debug)]
pub struct NodeData {
    pub node_id: String,
    pub state: NodeState,
    pub position: Option<SpatialPosition>,
    pub labels: HashMap<String, String>,
    pub last_summary_stats: HashMap<String, f64>,
    pub last_component_id: Option<String>,
    pub last_reason: Option<String>,
    pub last_updated: Instant,
}

/// Typed dependency relationship between two nodes (`from` depends on / routes through `to`).
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EdgeType {
    HardDepends,
    SoftDepends,
    RedundantGroup { group_id: String },
    RoutesThrough,
}

/// Provenance of a topology edge: static (compiled config) or dynamic (agent discovery with TTL).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdgeSource {
    Static,
    Dynamic { expires_at: Instant },
}

/// Edge payload stored inside `petgraph::stable_graph::StableDiGraph`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EdgeData {
    pub edge_type: EdgeType,
    pub source: EdgeSource,
    pub evidence: String,
}
