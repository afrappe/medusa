use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use petgraph::graph::NodeIndex;
use petgraph::stable_graph::StableDiGraph;
use petgraph::visit::EdgeRef;
use petgraph::Direction;

use crate::condensation::CondensationDag;
use crate::model::{EdgeData, EdgeType, NodeData, NodeState};

/// A failed node (or collapsed cycle supernode) with no failed causal upstream dependency.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootCause {
    pub node_id: String,
    pub impacted_nodes: Vec<String>,
}

/// A failed node (or supernode) suppressed because an upstream causal dependency is `Down`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Symptom {
    pub node_id: String,
    pub root_cause_id: String,
}

/// Consolidated Root Cause Analysis verdict over all currently `Down` nodes/supernodes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RcaReport {
    pub root_causes: Vec<RootCause>,
    pub symptoms: Vec<Symptom>,
}

impl RcaReport {
    pub fn is_empty(&self) -> bool {
        self.root_causes.is_empty() && self.symptoms.is_empty()
    }
}

/// Evaluates RCA over the acyclic condensation DAG without risk of cyclic recursion.
pub fn evaluate_rca(
    graph: &StableDiGraph<NodeData, EdgeData>,
    condensation: &CondensationDag,
) -> RcaReport {
    let mut memo: HashMap<NodeIndex, BTreeSet<String>> =
        HashMap::with_capacity(condensation.dag.node_count());
    let mut visiting: HashSet<NodeIndex> = HashSet::new();

    for scc_idx in condensation.dag.node_indices() {
        resolve_causes(scc_idx, graph, condensation, &mut memo, &mut visiting);
    }

    let mut root_cause_impacts: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut symptoms: Vec<Symptom> = Vec::new();

    for scc_idx in condensation.dag.node_indices() {
        if !is_scc_down(scc_idx, graph, condensation) {
            continue;
        }

        let Some(supernode) = condensation.dag.node_weight(scc_idx) else {
            continue;
        };

        let Some(causes) = memo.get(&scc_idx) else {
            continue;
        };

        if causes.len() == 1 && causes.contains(&supernode.id) {
            root_cause_impacts.entry(supernode.id.clone()).or_default();
        } else if let Some(primary_root_cause_id) = causes.iter().next() {
            symptoms.push(Symptom {
                node_id: supernode.id.clone(),
                root_cause_id: primary_root_cause_id.clone(),
            });
            root_cause_impacts
                .entry(primary_root_cause_id.clone())
                .or_default()
                .insert(supernode.id.clone());
        }
    }

    symptoms.sort_by(|a, b| a.node_id.cmp(&b.node_id));

    let root_causes = root_cause_impacts
        .into_iter()
        .map(|(node_id, impacted)| RootCause {
            node_id,
            impacted_nodes: impacted.into_iter().collect(),
        })
        .collect();

    RcaReport {
        root_causes,
        symptoms,
    }
}

fn is_scc_down(
    scc_idx: NodeIndex,
    graph: &StableDiGraph<NodeData, EdgeData>,
    condensation: &CondensationDag,
) -> bool {
    let Some(supernode) = condensation.dag.node_weight(scc_idx) else {
        return false;
    };

    supernode.members.iter().any(|orig_idx| {
        graph
            .node_weight(*orig_idx)
            .is_some_and(|node| node.state == NodeState::Down)
    })
}

/// Memoized DAG traversal computing the set of upstream root cause IDs affecting `scc_idx`.
///
/// Edge direction: `u -> v` means `u` depends on / routes through `v`.
/// - `HardDepends` and `RoutesThrough`: any failed ancestor propagates upward.
/// - `RedundantGroup { group_id }`: failure propagates only when ALL target nodes of that
///   `group_id` have a non-empty failure cause set.
/// - `SoftDepends`: never suppresses downstream failures.
fn resolve_causes(
    scc_idx: NodeIndex,
    graph: &StableDiGraph<NodeData, EdgeData>,
    condensation: &CondensationDag,
    memo: &mut HashMap<NodeIndex, BTreeSet<String>>,
    visiting: &mut HashSet<NodeIndex>,
) -> BTreeSet<String> {
    if let Some(cached) = memo.get(&scc_idx) {
        return cached.clone();
    }

    // Defensive guard (the condensation graph is acyclic by construction).
    if !visiting.insert(scc_idx) {
        return BTreeSet::new();
    }

    let mut inherited: BTreeSet<String> = BTreeSet::new();
    let mut redundant_groups: BTreeMap<String, Vec<NodeIndex>> = BTreeMap::new();

    for edge_ref in condensation
        .dag
        .edges_directed(scc_idx, Direction::Outgoing)
    {
        let target_scc = edge_ref.target();
        match edge_ref.weight() {
            EdgeType::HardDepends | EdgeType::RoutesThrough => {
                let target_causes = resolve_causes(target_scc, graph, condensation, memo, visiting);
                inherited.extend(target_causes);
            }
            EdgeType::RedundantGroup { group_id } => {
                redundant_groups
                    .entry(group_id.clone())
                    .or_default()
                    .push(target_scc);
            }
            EdgeType::SoftDepends => {}
        }
    }

    for targets in redundant_groups.values() {
        if targets.is_empty() {
            continue;
        }
        let mut group_causes: BTreeSet<String> = BTreeSet::new();
        let mut all_targets_failed = true;

        for &target_scc in targets {
            let target_causes = resolve_causes(target_scc, graph, condensation, memo, visiting);
            if target_causes.is_empty() {
                all_targets_failed = false;
                break;
            }
            group_causes.extend(target_causes);
        }

        if all_targets_failed {
            inherited.extend(group_causes);
        }
    }

    visiting.remove(&scc_idx);

    let result = if !inherited.is_empty() {
        inherited
    } else if is_scc_down(scc_idx, graph, condensation) {
        let mut self_cause = BTreeSet::new();
        if let Some(supernode) = condensation.dag.node_weight(scc_idx) {
            self_cause.insert(supernode.id.clone());
        }
        self_cause
    } else {
        BTreeSet::new()
    };

    memo.insert(scc_idx, result.clone());
    result
}
