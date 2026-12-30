use std::collections::{HashMap, HashSet};

use petgraph::algo::tarjan_scc;
use petgraph::graph::{DiGraph, NodeIndex};
use petgraph::stable_graph::StableDiGraph;
use petgraph::visit::{EdgeRef, IntoEdgeReferences};

use crate::model::{EdgeData, EdgeType, NodeData};

/// A Strongly Connected Component collapsed into a single vertex of the Condensation DAG.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuperNode {
    /// Deterministic identifier: the node's own `node_id` for a singleton SCC,
    /// or `scc:[id1,id2,...]` (sorted) for a multi-node cycle.
    pub id: String,
    /// Original `StableDiGraph` indices belonging to this SCC.
    pub members: Vec<NodeIndex>,
    /// Sorted `node_id`s of all members in this SCC.
    pub member_ids: Vec<String>,
}

impl SuperNode {
    /// Returns `true` when this supernode represents a cycle of two or more nodes.
    pub fn is_cycle(&self) -> bool {
        self.member_ids.len() > 1
    }
}

/// Acyclic condensation graph produced by collapsing all Tarjan SCCs into supernodes.
#[derive(Clone, Debug)]
pub struct CondensationDag {
    pub dag: DiGraph<SuperNode, EdgeType>,
    pub node_to_scc: HashMap<NodeIndex, NodeIndex>,
}

impl CondensationDag {
    /// Builds the condensation DAG in O(V + E) using `petgraph::algo::tarjan_scc`.
    pub fn build(graph: &StableDiGraph<NodeData, EdgeData>) -> Self {
        let sccs = tarjan_scc(graph);
        let mut dag: DiGraph<SuperNode, EdgeType> = DiGraph::with_capacity(sccs.len(), 0);
        let mut node_to_scc: HashMap<NodeIndex, NodeIndex> =
            HashMap::with_capacity(graph.node_count());

        for mut component in sccs {
            // Sort members by node_id for deterministic supernode naming and RCA ordering.
            component.sort_by(|a, b| {
                let id_a = graph.node_weight(*a).map_or("", |n| n.node_id.as_str());
                let id_b = graph.node_weight(*b).map_or("", |n| n.node_id.as_str());
                id_a.cmp(id_b)
            });

            let member_ids: Vec<String> = component
                .iter()
                .filter_map(|idx| graph.node_weight(*idx).map(|n| n.node_id.clone()))
                .collect();

            let id = if member_ids.len() == 1 {
                member_ids.first().cloned().unwrap_or_default()
            } else {
                format!("scc:[{}]", member_ids.join(","))
            };

            let scc_idx = dag.add_node(SuperNode {
                id,
                members: component.clone(),
                member_ids,
            });

            for orig_idx in component {
                node_to_scc.insert(orig_idx, scc_idx);
            }
        }

        let mut seen_edges: HashSet<(NodeIndex, NodeIndex, EdgeType)> = HashSet::new();

        for edge_ref in graph.edge_references() {
            let Some(&src_scc) = node_to_scc.get(&edge_ref.source()) else {
                continue;
            };
            let Some(&dst_scc) = node_to_scc.get(&edge_ref.target()) else {
                continue;
            };
            if src_scc == dst_scc {
                // Internal edges inside an SCC are collapsed into the supernode.
                continue;
            }

            let edge_type = edge_ref.weight().edge_type.clone();
            if seen_edges.insert((src_scc, dst_scc, edge_type.clone())) {
                dag.add_edge(src_scc, dst_scc, edge_type);
            }
        }

        Self { dag, node_to_scc }
    }

    /// Returns the number of supernodes in the condensation DAG.
    pub fn supernode_count(&self) -> usize {
        self.dag.node_count()
    }
}
