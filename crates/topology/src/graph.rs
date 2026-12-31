use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use petgraph::graph::{EdgeIndex, NodeIndex};
use petgraph::stable_graph::StableDiGraph;
use petgraph::visit::{EdgeRef, IntoEdgeReferences};
use petgraph::Direction;
use serde::{Deserialize, Serialize};
use tracing::{debug, trace};

use crate::condensation::CondensationDag;
use crate::error::TopologyError;
use crate::model::{EdgeData, EdgeSource, EdgeType, NodeData, NodeState, SpatialPosition};
use crate::rca::{evaluate_rca, trace_node_root_cause, RcaReport, RootCauseTrace};

/// Serializable snapshot of a node for `topology://graph/current` and query responses.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeSnapshot {
    pub node_id: String,
    pub state: NodeState,
    pub position: Option<SpatialPosition>,
    pub labels: BTreeMap<String, String>,
    pub last_summary_stats: BTreeMap<String, f64>,
    pub in_cycle: bool,
    pub impact_count: usize,
}

/// Serializable snapshot of a directed edge (`from` depends on / routes through `to`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EdgeSnapshot {
    pub from: String,
    pub to: String,
    pub edge_type: EdgeType,
    pub source: String,
    pub evidence: String,
}

/// Serializable snapshot of a Tarjan SCC supernode.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuperNodeSnapshot {
    pub id: String,
    pub members: Vec<String>,
    pub is_cycle: bool,
}

/// Full structured topology snapshot served by `topology://graph/current`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TopologySnapshot {
    pub nodes: Vec<NodeSnapshot>,
    pub edges: Vec<EdgeSnapshot>,
    pub supernodes: Vec<SuperNodeSnapshot>,
}

/// Detailed view of a single node served by `node://{id}/summary`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeSummary {
    pub node_id: String,
    pub state: NodeState,
    pub position: Option<SpatialPosition>,
    pub labels: BTreeMap<String, String>,
    pub last_summary_stats: BTreeMap<String, f64>,
    pub last_component_id: Option<String>,
    pub last_reason: Option<String>,
    pub in_cycle: bool,
    pub scc_id: String,
    pub scc_members: Vec<String>,
    pub direct_dependencies: Vec<String>,
    pub transitive_dependencies: Vec<String>,
    pub direct_dependents: Vec<String>,
    pub impacted_nodes: Vec<String>,
}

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

    pub fn nodes(&self) -> impl Iterator<Item = &NodeData> {
        self.graph.node_weights()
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
            last_summary_stats: HashMap::new(),
            last_component_id: None,
            last_reason: None,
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

    /// Updates a node's operational state together with its latest statistical summary (zero TSDB).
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
        let idx = self.ensure_node(node_id, now)?;
        let mut previous = NodeState::Ok;
        if let Some(node) = self.graph.node_weight_mut(idx) {
            previous = node.state;
            node.state = new_state;
            if let Some(pos) = position {
                node.position = Some(pos);
            }
            if component_id.is_some() {
                node.last_component_id = component_id;
            }
            if reason.is_some() {
                node.last_reason = reason;
            }
            if !summary_stats.is_empty() {
                node.last_summary_stats = summary_stats;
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

    /// Rebuilds the cached Tarjan SCC condensation DAG only if `dirty == true` or absent.
    pub fn refresh_condensation(&mut self) {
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
    }

    /// Lazily rebuilds the Tarjan SCC condensation DAG only when `dirty == true` or absent.
    pub fn ensure_condensation(&mut self) -> &CondensationDag {
        self.refresh_condensation();
        self.condensation
            .get_or_insert_with(|| CondensationDag::build(&self.graph))
    }

    /// Runs Root Cause Analysis over the cached Tarjan SCC condensation DAG.
    pub fn analyze_rca(&mut self) -> RcaReport {
        self.refresh_condensation();
        match self.condensation.as_ref() {
            Some(condensation) => evaluate_rca(&self.graph, condensation),
            None => RcaReport::default(),
        }
    }

    /// Read-only RCA evaluation safe for concurrent `RwLock::read()` callers.
    pub fn analyze_rca_ref(&self) -> RcaReport {
        let condensation = self.condensation_ref();
        evaluate_rca(&self.graph, &condensation)
    }

    /// Returns whether `node_id` belongs to a cycle SCC (supernode with > 1 members).
    pub fn is_in_cycle(&self, node_id: &str) -> bool {
        let Some(&orig_idx) = self.index_by_id.get(node_id) else {
            return false;
        };
        let condensation = self.condensation_ref();
        condensation
            .node_to_scc
            .get(&orig_idx)
            .and_then(|scc_idx| condensation.dag.node_weight(*scc_idx))
            .is_some_and(|sn| sn.is_cycle())
    }

    /// Returns all downstream nodes transitively impacted if `node_id` fails (over the
    /// Tarjan condensation DAG), excluding `node_id` itself, sorted deterministically.
    pub fn impacted_nodes(&self, node_id: &str) -> Vec<String> {
        let Some(&orig_idx) = self.index_by_id.get(node_id) else {
            return Vec::new();
        };
        let condensation = self.condensation_ref();
        self.impacted_nodes_with_condensation(orig_idx, node_id, &condensation)
    }

    /// Computes the shortest directed path (`from -> ... -> to`) using BFS.
    pub fn shortest_path(&self, from: &str, to: &str) -> Option<Vec<String>> {
        let &start = self.index_by_id.get(from)?;
        let &goal = self.index_by_id.get(to)?;

        if start == goal {
            return Some(vec![from.to_owned()]);
        }

        let mut visited: HashSet<NodeIndex> = HashSet::new();
        let mut parent: HashMap<NodeIndex, NodeIndex> = HashMap::new();
        let mut queue: VecDeque<NodeIndex> = VecDeque::new();

        visited.insert(start);
        queue.push_back(start);

        while let Some(curr) = queue.pop_front() {
            let mut neighbors: Vec<(String, NodeIndex)> = self
                .graph
                .edges_directed(curr, Direction::Outgoing)
                .filter_map(|e| {
                    let target = e.target();
                    self.graph
                        .node_weight(target)
                        .map(|n| (n.node_id.clone(), target))
                })
                .collect();
            neighbors.sort_by(|a, b| a.0.cmp(&b.0));

            for (_, next) in neighbors {
                if !visited.insert(next) {
                    continue;
                }
                parent.insert(next, curr);
                if next == goal {
                    let mut path = Vec::new();
                    let mut step = goal;
                    while let Some(node) = self.graph.node_weight(step) {
                        path.push(node.node_id.clone());
                        if step == start {
                            break;
                        }
                        match parent.get(&step) {
                            Some(&prev) => step = prev,
                            None => break,
                        }
                    }
                    path.reverse();
                    return Some(path);
                }
                queue.push_back(next);
            }
        }

        None
    }

    /// Explains why `node_id` is affected by tracing upward over the Tarjan condensation DAG.
    pub fn trace_root_cause(&self, node_id: &str) -> Option<RootCauseTrace> {
        let &orig_idx = self.index_by_id.get(node_id)?;
        let condensation = self.condensation_ref();
        trace_node_root_cause(orig_idx, &self.graph, &condensation)
    }

    /// Produces a full serializable snapshot of nodes, edges, and Tarjan SCC supernodes.
    pub fn snapshot(&self) -> TopologySnapshot {
        let condensation = self.condensation_ref();

        let mut nodes: Vec<NodeSnapshot> = self
            .index_by_id
            .iter()
            .filter_map(|(id, &orig_idx)| {
                let node = self.graph.node_weight(orig_idx)?;
                let in_cycle = condensation
                    .node_to_scc
                    .get(&orig_idx)
                    .and_then(|scc_idx| condensation.dag.node_weight(*scc_idx))
                    .is_some_and(|sn| sn.is_cycle());
                let impact_count = self
                    .impacted_nodes_with_condensation(orig_idx, id, &condensation)
                    .len();

                Some(NodeSnapshot {
                    node_id: node.node_id.clone(),
                    state: node.state,
                    position: node.position.clone(),
                    labels: node
                        .labels
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                    last_summary_stats: node
                        .last_summary_stats
                        .iter()
                        .map(|(k, v)| (k.clone(), *v))
                        .collect(),
                    in_cycle,
                    impact_count,
                })
            })
            .collect();
        nodes.sort_by(|a, b| a.node_id.cmp(&b.node_id));

        let mut edges: Vec<EdgeSnapshot> = self
            .graph
            .edge_references()
            .filter_map(|edge_ref| {
                let from = self.graph.node_weight(edge_ref.source())?.node_id.clone();
                let to = self.graph.node_weight(edge_ref.target())?.node_id.clone();
                let source = match edge_ref.weight().source {
                    EdgeSource::Static => "static".to_owned(),
                    EdgeSource::Dynamic { .. } => "dynamic".to_owned(),
                };
                Some(EdgeSnapshot {
                    from,
                    to,
                    edge_type: edge_ref.weight().edge_type.clone(),
                    source,
                    evidence: edge_ref.weight().evidence.clone(),
                })
            })
            .collect();
        edges.sort_by(|a, b| (&a.from, &a.to, &a.evidence).cmp(&(&b.from, &b.to, &b.evidence)));

        let mut supernodes: Vec<SuperNodeSnapshot> = condensation
            .dag
            .node_weights()
            .map(|sn| SuperNodeSnapshot {
                id: sn.id.clone(),
                members: sn.member_ids.clone(),
                is_cycle: sn.is_cycle(),
            })
            .collect();
        supernodes.sort_by(|a, b| a.id.cmp(&b.id));

        TopologySnapshot {
            nodes,
            edges,
            supernodes,
        }
    }

    /// Produces a detailed summary for a single node (`node://{id}/summary`).
    pub fn node_summary(&self, node_id: &str) -> Option<NodeSummary> {
        let &orig_idx = self.index_by_id.get(node_id)?;
        let node = self.graph.node_weight(orig_idx)?;
        let condensation = self.condensation_ref();
        let &scc_idx = condensation.node_to_scc.get(&orig_idx)?;
        let supernode = condensation.dag.node_weight(scc_idx)?;

        let direct_dependencies = self.direct_neighbors(orig_idx, Direction::Outgoing);
        let direct_dependents = self.direct_neighbors(orig_idx, Direction::Incoming);
        let transitive_dependencies = self.transitive_dependencies(orig_idx, node_id);
        let impacted_nodes =
            self.impacted_nodes_with_condensation(orig_idx, node_id, &condensation);

        Some(NodeSummary {
            node_id: node.node_id.clone(),
            state: node.state,
            position: node.position.clone(),
            labels: node
                .labels
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            last_summary_stats: node
                .last_summary_stats
                .iter()
                .map(|(k, v)| (k.clone(), *v))
                .collect(),
            last_component_id: node.last_component_id.clone(),
            last_reason: node.last_reason.clone(),
            in_cycle: supernode.is_cycle(),
            scc_id: supernode.id.clone(),
            scc_members: supernode.member_ids.clone(),
            direct_dependencies,
            transitive_dependencies,
            direct_dependents,
            impacted_nodes,
        })
    }

    fn condensation_ref(&self) -> Cow<'_, CondensationDag> {
        if !self.dirty {
            if let Some(ref cached) = self.condensation {
                return Cow::Borrowed(cached);
            }
        }
        Cow::Owned(CondensationDag::build(&self.graph))
    }

    fn direct_neighbors(&self, orig_idx: NodeIndex, dir: Direction) -> Vec<String> {
        let mut set: BTreeSet<String> = BTreeSet::new();
        for edge_ref in self.graph.edges_directed(orig_idx, dir) {
            let neighbor_idx = match dir {
                Direction::Outgoing => edge_ref.target(),
                Direction::Incoming => edge_ref.source(),
            };
            if let Some(neighbor) = self.graph.node_weight(neighbor_idx) {
                set.insert(neighbor.node_id.clone());
            }
        }
        set.into_iter().collect()
    }

    fn transitive_dependencies(&self, start_idx: NodeIndex, start_id: &str) -> Vec<String> {
        let mut visited: HashSet<NodeIndex> = HashSet::new();
        let mut queue: VecDeque<NodeIndex> = VecDeque::new();
        let mut deps: BTreeSet<String> = BTreeSet::new();

        visited.insert(start_idx);
        queue.push_back(start_idx);

        while let Some(curr) = queue.pop_front() {
            for edge_ref in self.graph.edges_directed(curr, Direction::Outgoing) {
                let next = edge_ref.target();
                if visited.insert(next) {
                    if let Some(node) = self.graph.node_weight(next) {
                        if node.node_id != start_id {
                            deps.insert(node.node_id.clone());
                        }
                    }
                    queue.push_back(next);
                }
            }
        }

        deps.into_iter().collect()
    }

    fn impacted_nodes_with_condensation(
        &self,
        orig_idx: NodeIndex,
        node_id: &str,
        condensation: &CondensationDag,
    ) -> Vec<String> {
        let Some(&start_scc) = condensation.node_to_scc.get(&orig_idx) else {
            return Vec::new();
        };

        let mut visited_sccs: HashSet<NodeIndex> = HashSet::new();
        let mut queue: VecDeque<NodeIndex> = VecDeque::new();
        let mut impacted: BTreeSet<String> = BTreeSet::new();

        visited_sccs.insert(start_scc);
        queue.push_back(start_scc);

        while let Some(curr_scc) = queue.pop_front() {
            if let Some(sn) = condensation.dag.node_weight(curr_scc) {
                for member in &sn.member_ids {
                    if member != node_id {
                        impacted.insert(member.clone());
                    }
                }
            }

            // Incoming edges on the condensation DAG are downstream dependents (`child -> parent`).
            for edge_ref in condensation
                .dag
                .edges_directed(curr_scc, Direction::Incoming)
            {
                let dependent_scc = edge_ref.source();
                if visited_sccs.insert(dependent_scc) {
                    queue.push_back(dependent_scc);
                }
            }
        }

        impacted.into_iter().collect()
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
