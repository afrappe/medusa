use std::collections::HashMap;
use std::time::{Duration, Instant};

use petgraph::graph::{EdgeIndex, NodeIndex};
use petgraph::stable_graph::StableDiGraph;
use petgraph::visit::{EdgeRef, IntoEdgeReferences};
use petgraph::Direction;
use tracing::{debug, trace};

use crate::condensation::CondensationDag;
use crate::error::TopologyError;
use crate::model::{EdgeData, EdgeSource, EdgeType, NodeData, NodeState, SpatialPosition};
use crate::rca::{evaluate_rca, RcaReport};

/// In-memory dependency graph with O(1) `node_id` lookup, hybrid static/dynamic edges with TTL,
/// lazy Tarjan SCC condensation DAG caching, and Root Cause Analysis (RCA).
///
/// Edge orientation: a directed edge `(from -> to)` means **`from` depends on / routes through `to`**.
#[derive(Debug)]
pub struct TopologyGraph {
    graph: StableDiGraph<NodeData, EdgeData>,
    index_by_id: HashMap<String, NodeIndex>,
    dirty: bool,
    condensation: Option<CondensationDag>,
    condensation_rebuilds: u64,
}

impl Default for TopologyGraph {
    fn default() -> Self {
        Self::new()
    }
}

impl TopologyGraph {
    pub fn new() -> Self {
        Self {
            graph: StableDiGraph::new(),
            index_by_id: HashMap::new(),
            dirty: true,
            condensation: None,
            condensation_rebuilds: 0,
        }
    }

    pub fn node_count(&self) -> usize {
        self.graph.node_count()
    }

    pub fn edge_count(&self) -> usize {
        self.graph.edge_count()
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn condensation_rebuilds(&self) -> u64 {
        self.condensation_rebuilds
    }

    pub fn get_node(&self, node_id: &str) -> Option<&NodeData> {
        let idx = self.index_by_id.get(node_id)?;
        self.graph.node_weight(*idx)
    }

    pub fn node_index(&self, node_id: &str) -> Option<NodeIndex> {
        self.index_by_id.get(node_id).copied()
    }

    /// Ensures a node exists in the graph, creating it in `NodeState::Ok` if absent.
    pub fn ensure_node(&mut self, node_id: &str, now: Instant) -> Result<NodeIndex, TopologyError> {
        validate_node_id(node_id)?;

        if let Some(&idx) = self.index_by_id.get(node_id) {
            return Ok(idx);
        }

        let owned_id = node_id.to_owned();
        let idx = self.graph.add_node(NodeData {
            node_id: owned_id.clone(),
            state: NodeState::Ok,
            position: None,
            labels: HashMap::new(),
            last_updated: now,
        });
        self.index_by_id.insert(owned_id, idx);
        self.dirty = true;
        Ok(idx)
    }

    /// Registers or updates node metadata (`state`, `position`, `labels`) without invalidating
    /// the cached condensation DAG when the node already exists.
    pub fn upsert_node(
        &mut self,
        node_id: &str,
        state: Option<NodeState>,
        position: Option<SpatialPosition>,
        labels: Option<HashMap<String, String>>,
        now: Instant,
    ) -> Result<NodeIndex, TopologyError> {
        let idx = self.ensure_node(node_id, now)?;
        if let Some(node) = self.graph.node_weight_mut(idx) {
            if let Some(new_state) = state {
                node.state = new_state;
            }
            if let Some(pos) = position {
                node.position = Some(pos);
            }
            if let Some(new_labels) = labels {
                node.labels = new_labels;
            }
            node.last_updated = now;
        }
        Ok(idx)
    }

    /// Updates a node's operational state (and optional spatial position), creating the node if
    /// it was not previously registered (e.g., remote probed target from `StateDelta.target_node_id`).
    /// Returns the previous state of the node.
    pub fn set_node_state(
        &mut self,
        node_id: &str,
        new_state: NodeState,
        position: Option<SpatialPosition>,
        now: Instant,
    ) -> Result<NodeState, TopologyError> {
        let idx = self.ensure_node(node_id, now)?;
        let mut previous = NodeState::Ok;
        if let Some(node) = self.graph.node_weight_mut(idx) {
            previous = node.state;
            node.state = new_state;
            if let Some(pos) = position {
                node.position = Some(pos);
            }
            node.last_updated = now;
        }
        Ok(previous)
    }

    /// Inserts or upgrades a static edge (`from` depends on `to`) using `Instant::now()`.
    pub fn upsert_static_edge(
        &mut self,
        from: &str,
        to: &str,
        edge_type: EdgeType,
        evidence: impl Into<String>,
    ) -> Result<(), TopologyError> {
        self.upsert_static_edge_at(from, to, edge_type, evidence, Instant::now())
    }

    /// Inserts or upgrades a static edge (`from` depends on `to`) at an explicit timestamp.
    pub fn upsert_static_edge_at(
        &mut self,
        from: &str,
        to: &str,
        edge_type: EdgeType,
        evidence: impl Into<String>,
        now: Instant,
    ) -> Result<(), TopologyError> {
        validate_edge_inputs(from, to, &edge_type)?;
        let from_idx = self.ensure_node(from, now)?;
        let to_idx = self.ensure_node(to, now)?;
        let evidence = evidence.into();

        if let Some(existing_idx) = self.find_edge(from_idx, to_idx, &edge_type) {
            if let Some(edge) = self.graph.edge_weight_mut(existing_idx) {
                edge.source = EdgeSource::Static;
                edge.evidence = evidence;
            }
            return Ok(());
        }

        self.graph.add_edge(
            from_idx,
            to_idx,
            EdgeData {
                edge_type,
                source: EdgeSource::Static,
                evidence,
            },
        );
        self.dirty = true;
        Ok(())
    }

    /// Inserts or refreshes a dynamic edge (`from` depends on `to`) with a TTL using `Instant::now()`.
    ///
    /// If a `Static` edge already exists with the same `(from, to, edge_type)`, it is preserved
    /// untouched and `Ok(false)` is returned.
    pub fn upsert_dynamic_edge(
        &mut self,
        from: &str,
        to: &str,
        edge_type: EdgeType,
        ttl: Duration,
        evidence: impl Into<String>,
    ) -> Result<bool, TopologyError> {
        self.upsert_dynamic_edge_at(from, to, edge_type, ttl, evidence, Instant::now())
    }

    /// Inserts or refreshes a dynamic edge (`from` depends on `to`) at an explicit timestamp.
    ///
    /// If a `Static` edge already exists with the same `(from, to, edge_type)`, it is NOT
    /// overwritten and will NOT expire (`Ok(false)`).
    pub fn upsert_dynamic_edge_at(
        &mut self,
        from: &str,
        to: &str,
        edge_type: EdgeType,
        ttl: Duration,
        evidence: impl Into<String>,
        now: Instant,
    ) -> Result<bool, TopologyError> {
        validate_edge_inputs(from, to, &edge_type)?;
        let from_idx = self.ensure_node(from, now)?;
        let to_idx = self.ensure_node(to, now)?;
        let expires_at = now + ttl;
        let evidence = evidence.into();

        if let Some(existing_idx) = self.find_edge(from_idx, to_idx, &edge_type) {
            if let Some(edge) = self.graph.edge_weight_mut(existing_idx) {
                match edge.source {
                    EdgeSource::Static => {
                        trace!(
                            from,
                            to,
                            ?edge_type,
                            "ignoring dynamic edge update: static edge takes precedence"
                        );
                        return Ok(false);
                    }
                    EdgeSource::Dynamic { .. } => {
                        edge.source = EdgeSource::Dynamic { expires_at };
                        edge.evidence = evidence;
                        return Ok(true);
                    }
                }
            }
        }

        self.graph.add_edge(
            from_idx,
            to_idx,
            EdgeData {
                edge_type,
                source: EdgeSource::Dynamic { expires_at },
                evidence,
            },
        );
        self.dirty = true;
        Ok(true)
    }

    /// Removes all dynamic edges whose `expires_at <= now`.
    /// Marks the topology as `dirty = true` only when at least one edge was removed.
    pub fn prune_expired_edges(&mut self, now: Instant) -> usize {
        let expired: Vec<EdgeIndex> = self
            .graph
            .edge_references()
            .filter_map(|edge_ref| match edge_ref.weight().source {
                EdgeSource::Dynamic { expires_at } if expires_at <= now => Some(edge_ref.id()),
                EdgeSource::Static | EdgeSource::Dynamic { .. } => None,
            })
            .collect();

        let mut removed = 0usize;
        for edge_idx in expired {
            if self.graph.remove_edge(edge_idx).is_some() {
                removed = removed.saturating_add(1);
            }
        }

        if removed > 0 {
            self.dirty = true;
            debug!(removed, "pruned expired dynamic topology edges");
        }

        removed
    }

    /// Returns whether an edge with `(from, to, edge_type)` currently exists.
    pub fn has_edge(&self, from: &str, to: &str, edge_type: &EdgeType) -> bool {
        let Some(&from_idx) = self.index_by_id.get(from) else {
            return false;
        };
        let Some(&to_idx) = self.index_by_id.get(to) else {
            return false;
        };
        self.find_edge(from_idx, to_idx, edge_type).is_some()
    }

    /// Lazily rebuilds the Tarjan SCC condensation DAG only when `dirty == true` or absent.
    pub fn ensure_condensation(&mut self) -> &CondensationDag {
        if self.dirty || self.condensation.is_none() {
            let built = CondensationDag::build(&self.graph);
            self.condensation_rebuilds = self.condensation_rebuilds.saturating_add(1);
            debug!(
                nodes = self.graph.node_count(),
                edges = self.graph.edge_count(),
                supernodes = built.supernode_count(),
                rebuilds = self.condensation_rebuilds,
                "rebuilt Tarjan SCC condensation DAG"
            );
            self.condensation = Some(built);
            self.dirty = false;
        }

        // `self.condensation` is guaranteed `Some` after the block above.
        self.condensation
            .get_or_insert_with(|| CondensationDag::build(&self.graph))
    }

    /// Runs Root Cause Analysis over the cached Tarjan SCC condensation DAG.
    pub fn analyze_rca(&mut self) -> RcaReport {
        if self.dirty || self.condensation.is_none() {
            let built = CondensationDag::build(&self.graph);
            self.condensation_rebuilds = self.condensation_rebuilds.saturating_add(1);
            debug!(
                nodes = self.graph.node_count(),
                edges = self.graph.edge_count(),
                supernodes = built.supernode_count(),
                rebuilds = self.condensation_rebuilds,
                "rebuilt Tarjan SCC condensation DAG for RCA"
            );
            self.condensation = Some(built);
            self.dirty = false;
        }

        match self.condensation.as_ref() {
            Some(condensation) => evaluate_rca(&self.graph, condensation),
            None => RcaReport::default(),
        }
    }

    fn find_edge(
        &self,
        from_idx: NodeIndex,
        to_idx: NodeIndex,
        edge_type: &EdgeType,
    ) -> Option<EdgeIndex> {
        self.graph
            .edges_directed(from_idx, Direction::Outgoing)
            .find(|edge_ref| {
                edge_ref.target() == to_idx && &edge_ref.weight().edge_type == edge_type
            })
            .map(|edge_ref| edge_ref.id())
    }
}

fn validate_node_id(node_id: &str) -> Result<(), TopologyError> {
    if node_id.trim().is_empty() {
        return Err(TopologyError::EmptyNodeId);
    }
    Ok(())
}

fn validate_edge_inputs(from: &str, to: &str, edge_type: &EdgeType) -> Result<(), TopologyError> {
    validate_node_id(from)?;
    validate_node_id(to)?;

    if from == to {
        return Err(TopologyError::SelfLoop {
            node_id: from.to_owned(),
        });
    }

    if let EdgeType::RedundantGroup { group_id } = edge_type {
        if group_id.trim().is_empty() {
            return Err(TopologyError::EmptyGroupId);
        }
    }

    Ok(())
}
