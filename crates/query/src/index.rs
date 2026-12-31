use std::collections::{HashMap, HashSet};

use topology::{NodeState, TopologyGraph};

/// Lightweight in-memory inverted index for O(1) node filtering by `state` and `label` key-value
/// pairs prior to running graph traversals.
#[derive(Clone, Debug, Default)]
pub struct InvertedIndex {
    by_state: HashMap<NodeState, HashSet<String>>,
    by_label: HashMap<(String, String), HashSet<String>>,
    node_states: HashMap<String, NodeState>,
    node_labels: HashMap<String, HashMap<String, String>>,
    all_nodes: HashSet<String>,
}

impl InvertedIndex {
    pub fn new() -> Self {
        Self::default()
    }

    /// Builds a complete inverted index from an existing [`TopologyGraph`].
    pub fn from_graph(graph: &TopologyGraph) -> Self {
        let mut index = Self::new();
        for node in graph.nodes() {
            index.upsert_node(&node.node_id, node.state, Some(&node.labels));
        }
        index
    }

    /// Incrementally registers or updates a node's state and optional label map in O(labels).
    pub fn upsert_node(
        &mut self,
        node_id: &str,
        state: NodeState,
        labels: Option<&HashMap<String, String>>,
    ) {
        self.update_state(node_id, state);

        if let Some(new_labels) = labels {
            if let Some(old_labels) = self.node_labels.get(node_id) {
                for (k, v) in old_labels {
                    if let Some(set) = self.by_label.get_mut(&(k.clone(), v.clone())) {
                        set.remove(node_id);
                        if set.is_empty() {
                            self.by_label.remove(&(k.clone(), v.clone()));
                        }
                    }
                }
            }

            for (k, v) in new_labels {
                self.by_label
                    .entry((k.clone(), v.clone()))
                    .or_default()
                    .insert(node_id.to_owned());
            }

            self.node_labels
                .insert(node_id.to_owned(), new_labels.clone());
        }
    }

    /// Incrementally updates a node's state bucket in O(1).
    pub fn update_state(&mut self, node_id: &str, new_state: NodeState) {
        if let Some(old_state) = self.node_states.insert(node_id.to_owned(), new_state) {
            if old_state != new_state {
                if let Some(set) = self.by_state.get_mut(&old_state) {
                    set.remove(node_id);
                    if set.is_empty() {
                        self.by_state.remove(&old_state);
                    }
                }
            }
        }
        self.all_nodes.insert(node_id.to_owned());
        self.by_state
            .entry(new_state)
            .or_default()
            .insert(node_id.to_owned());
    }

    /// O(1) lookup of all node IDs currently in `state`.
    pub fn nodes_with_state(&self, state: NodeState) -> Option<&HashSet<String>> {
        self.by_state.get(&state)
    }

    /// O(1) lookup of all node IDs carrying `label.<key> == <value>`.
    pub fn nodes_with_label(&self, key: &str, value: &str) -> Option<&HashSet<String>> {
        // Direct lookup via tuple key.
        self.by_label.get(&(key.to_owned(), value.to_owned()))
    }

    pub fn all_nodes(&self) -> &HashSet<String> {
        &self.all_nodes
    }

    pub fn len(&self) -> usize {
        self.all_nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.all_nodes.is_empty()
    }
}
