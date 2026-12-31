use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};
use topology::{NodeState, RcaReport, SpatialPosition, TopologyGraph};
use tracing::debug;

use crate::ast::{CompareOp, EqualityOp, Expr, Predicate, Query};
use crate::error::QueryError;
use crate::index::InvertedIndex;
use crate::parser::{parse_query, DEFAULT_MAX_RECURSION_DEPTH};

pub const DEFAULT_RESULT_LIMIT: usize = 100;
pub const DEFAULT_MAX_RESULT_LIMIT: usize = 1_000;

/// Guardrails protecting the core server from overly deep or oversized queries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueryLimits {
    pub max_recursion_depth: usize,
    pub default_limit: usize,
    pub max_limit: usize,
}

impl Default for QueryLimits {
    fn default() -> Self {
        Self {
            max_recursion_depth: DEFAULT_MAX_RECURSION_DEPTH,
            default_limit: DEFAULT_RESULT_LIMIT,
            max_limit: DEFAULT_MAX_RESULT_LIMIT,
        }
    }
}

/// Matched node record returned by `FIND nodes`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeMatch {
    pub node_id: String,
    pub state: NodeState,
    pub labels: BTreeMap<String, String>,
    pub position: Option<SpatialPosition>,
    pub impact_count: usize,
    pub in_cycle: bool,
}

/// Structured JSON-serializable query output.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum QueryResult {
    Nodes {
        total_matched: usize,
        returned: usize,
        nodes: Vec<NodeMatch>,
    },
    Impacted {
        source_node_id: String,
        total_impacted: usize,
        impacted_nodes: Vec<String>,
    },
    Path {
        from: String,
        to: String,
        found: bool,
        path: Vec<String>,
    },
    RootCauses {
        report: RcaReport,
    },
}

/// DSL query executor backed by an O(1) [`InvertedIndex`] and [`TopologyGraph`].
#[derive(Clone, Copy, Debug, Default)]
pub struct QueryEngine {
    limits: QueryLimits,
}

impl QueryEngine {
    pub fn new(limits: QueryLimits) -> Self {
        Self { limits }
    }

    pub fn limits(&self) -> QueryLimits {
        self.limits
    }

    /// Parses and executes `dsl` against `graph` using a pre-maintained [`InvertedIndex`].
    pub fn execute(
        &self,
        dsl: &str,
        graph: &TopologyGraph,
        index: &InvertedIndex,
    ) -> Result<QueryResult, QueryError> {
        let query = parse_query(dsl, self.limits.max_recursion_depth)?;
        debug!(?query, "executing DSL query");
        self.execute_ast(&query, graph, index)
    }

    /// Convenience helper that builds a fresh [`InvertedIndex`] from `graph` before executing `dsl`.
    pub fn execute_on_graph(
        &self,
        dsl: &str,
        graph: &TopologyGraph,
    ) -> Result<QueryResult, QueryError> {
        let index = InvertedIndex::from_graph(graph);
        self.execute(dsl, graph, &index)
    }

    /// Evaluates a parsed [`Query`] AST.
    pub fn execute_ast(
        &self,
        query: &Query,
        graph: &TopologyGraph,
        index: &InvertedIndex,
    ) -> Result<QueryResult, QueryError> {
        match query {
            Query::FindNodes { filter, limit } => {
                let candidates = match filter {
                    Some(expr) => eval_expr(expr, graph, index, index.all_nodes()),
                    None => index.all_nodes().clone(),
                };

                let mut sorted_ids: Vec<String> = candidates.into_iter().collect();
                sorted_ids.sort();

                let total_matched = sorted_ids.len();
                let effective_limit = self.clamp_limit(*limit);

                let nodes: Vec<NodeMatch> = sorted_ids
                    .into_iter()
                    .take(effective_limit)
                    .filter_map(|id| {
                        let node = graph.get_node(&id)?;
                        Some(NodeMatch {
                            node_id: node.node_id.clone(),
                            state: node.state,
                            labels: node
                                .labels
                                .iter()
                                .map(|(k, v)| (k.clone(), v.clone()))
                                .collect(),
                            position: node.position.clone(),
                            impact_count: graph.impacted_nodes(&id).len(),
                            in_cycle: graph.is_in_cycle(&id),
                        })
                    })
                    .collect();

                Ok(QueryResult::Nodes {
                    total_matched,
                    returned: nodes.len(),
                    nodes,
                })
            }
            Query::FindImpacted { node_id, limit } => {
                if graph.get_node(node_id).is_none() {
                    return Err(QueryError::NodeNotFound(node_id.clone()));
                }
                let mut impacted = graph.impacted_nodes(node_id);
                let total_impacted = impacted.len();
                let effective_limit = self.clamp_limit(*limit);
                impacted.truncate(effective_limit);

                Ok(QueryResult::Impacted {
                    source_node_id: node_id.clone(),
                    total_impacted,
                    impacted_nodes: impacted,
                })
            }
            Query::FindPath { from, to } => {
                if graph.get_node(from).is_none() {
                    return Err(QueryError::NodeNotFound(from.clone()));
                }
                if graph.get_node(to).is_none() {
                    return Err(QueryError::NodeNotFound(to.clone()));
                }
                match graph.shortest_path(from, to) {
                    Some(path) => Ok(QueryResult::Path {
                        from: from.clone(),
                        to: to.clone(),
                        found: true,
                        path,
                    }),
                    None => Ok(QueryResult::Path {
                        from: from.clone(),
                        to: to.clone(),
                        found: false,
                        path: Vec::new(),
                    }),
                }
            }
            Query::FindRootCauses { limit } => {
                let mut report = graph.analyze_rca_ref();
                if let Some(requested) = limit {
                    let effective = (*requested).min(self.limits.max_limit);
                    report.root_causes.truncate(effective);
                }
                Ok(QueryResult::RootCauses { report })
            }
        }
    }

    fn clamp_limit(&self, requested: Option<usize>) -> usize {
        requested
            .unwrap_or(self.limits.default_limit)
            .min(self.limits.max_limit)
    }
}

/// Evaluates `expr` over `scope`, using O(1) inverted index lookups first to prune candidate sets
/// before computing any graph traversal predicates (`impact_count`, `in_cycle`).
fn eval_expr(
    expr: &Expr,
    graph: &TopologyGraph,
    index: &InvertedIndex,
    scope: &HashSet<String>,
) -> HashSet<String> {
    if scope.is_empty() {
        return HashSet::new();
    }

    match expr {
        Expr::Or(lhs, rhs) => {
            let mut left = eval_expr(lhs, graph, index, scope);
            let right = eval_expr(rhs, graph, index, scope);
            left.extend(right);
            left
        }
        Expr::And(lhs, rhs) => {
            // Execute index-backed side first to shrink the candidate set before graph traversals.
            if is_index_backed(rhs) && !is_index_backed(lhs) {
                let pruned = eval_expr(rhs, graph, index, scope);
                eval_expr(lhs, graph, index, &pruned)
            } else {
                let pruned = eval_expr(lhs, graph, index, scope);
                eval_expr(rhs, graph, index, &pruned)
            }
        }
        Expr::Not(inner) => {
            let matched = eval_expr(inner, graph, index, scope);
            scope.difference(&matched).cloned().collect()
        }
        Expr::Predicate(pred) => eval_predicate(pred, graph, index, scope),
    }
}

fn is_index_backed(expr: &Expr) -> bool {
    matches!(
        expr,
        Expr::Predicate(
            Predicate::State {
                op: EqualityOp::Eq,
                ..
            } | Predicate::Label {
                op: EqualityOp::Eq,
                ..
            }
        )
    )
}

fn eval_predicate(
    pred: &Predicate,
    graph: &TopologyGraph,
    index: &InvertedIndex,
    scope: &HashSet<String>,
) -> HashSet<String> {
    match pred {
        Predicate::State { op, value } => {
            let matching = index.nodes_with_state(*value);
            apply_equality_lookup(*op, matching, scope)
        }
        Predicate::Label { key, op, value } => {
            let matching = index.nodes_with_label(key, value);
            apply_equality_lookup(*op, matching, scope)
        }
        Predicate::ImpactCount { op, value } => scope
            .iter()
            .filter(|id| {
                let count = graph.impacted_nodes(id).len();
                compare_usize(count, *op, *value)
            })
            .cloned()
            .collect(),
        Predicate::InCycle { op, value } => scope
            .iter()
            .filter(|id| {
                let in_cycle = graph.is_in_cycle(id);
                match op {
                    EqualityOp::Eq => in_cycle == *value,
                    EqualityOp::Ne => in_cycle != *value,
                }
            })
            .cloned()
            .collect(),
    }
}

fn apply_equality_lookup(
    op: EqualityOp,
    bucket: Option<&HashSet<String>>,
    scope: &HashSet<String>,
) -> HashSet<String> {
    match op {
        EqualityOp::Eq => match bucket {
            Some(set) => {
                // Iterate over the smaller set for O(min(|bucket|, |scope|)).
                if set.len() <= scope.len() {
                    set.iter()
                        .filter(|id| scope.contains(*id))
                        .cloned()
                        .collect()
                } else {
                    scope
                        .iter()
                        .filter(|id| set.contains(*id))
                        .cloned()
                        .collect()
                }
            }
            None => HashSet::new(),
        },
        EqualityOp::Ne => match bucket {
            Some(set) => scope.difference(set).cloned().collect(),
            None => scope.clone(),
        },
    }
}

fn compare_usize(actual: usize, op: CompareOp, expected: usize) -> bool {
    match op {
        CompareOp::Eq => actual == expected,
        CompareOp::Ne => actual != expected,
        CompareOp::Gt => actual > expected,
        CompareOp::Ge => actual >= expected,
        CompareOp::Lt => actual < expected,
        CompareOp::Le => actual <= expected,
    }
}
