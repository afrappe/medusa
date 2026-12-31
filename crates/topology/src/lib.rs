#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::print_stdout,
        clippy::print_stderr
    )
)]

pub mod condensation;
pub mod debounce;
pub mod error;
pub mod graph;
pub mod model;
pub mod rca;

pub use condensation::{CondensationDag, SuperNode};
pub use debounce::{PendingTransition, RcaDebouncer, DEFAULT_DEBOUNCE_WINDOW};
pub use error::TopologyError;
pub use graph::{
    EdgeSnapshot, NodeSnapshot, NodeSummary, SuperNodeSnapshot, TopologyGraph, TopologySnapshot,
};
pub use model::{EdgeData, EdgeSource, EdgeType, NodeData, NodeState, SpatialPosition};
pub use rca::{RcaReport, RootCause, RootCauseTrace, Symptom};

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    #[test]
    fn transitive_dependency_chain_suppresses_downstream_symptom() {
        let now = Instant::now();
        let mut graph = TopologyGraph::new();

        // Transitive dependency chain: D -> C -> B -> A (D depends on C, C on B, B on A).
        graph
            .upsert_static_edge_at("B", "A", EdgeType::HardDepends, "b->a", now)
            .expect("insert B->A");
        graph
            .upsert_static_edge_at("C", "B", EdgeType::HardDepends, "c->b", now)
            .expect("insert C->B");
        graph
            .upsert_static_edge_at("D", "C", EdgeType::HardDepends, "d->c", now)
            .expect("insert D->C");

        graph
            .set_node_state("A", NodeState::Down, None, now)
            .expect("A down");
        graph
            .set_node_state("D", NodeState::Down, None, now)
            .expect("D down");

        let report = graph.analyze_rca();
        assert_eq!(
            report.root_causes,
            vec![RootCause {
                node_id: "A".to_owned(),
                impacted_nodes: vec!["D".to_owned()],
            }]
        );
        assert_eq!(
            report.symptoms,
            vec![Symptom {
                node_id: "D".to_owned(),
                root_cause_id: "A".to_owned(),
            }]
        );

        // Repeated RCA with no structural changes reuses cached condensation DAG.
        let rebuilds_before = graph.condensation_rebuilds();
        assert!(!graph.is_dirty());
        let _ = graph.analyze_rca();
        assert_eq!(graph.condensation_rebuilds(), rebuilds_before);
    }

    #[test]
    fn recursive_cycle_collapsed_by_tarjan_suppresses_dependent_app() {
        let now = Instant::now();
        let mut graph = TopologyGraph::new();

        // Cycle: DNS <-> Auth, plus App -> Auth.
        graph
            .upsert_static_edge_at("DNS", "Auth", EdgeType::HardDepends, "dns->auth", now)
            .expect("DNS->Auth");
        graph
            .upsert_static_edge_at("Auth", "DNS", EdgeType::HardDepends, "auth->dns", now)
            .expect("Auth->DNS");
        graph
            .upsert_static_edge_at("App", "Auth", EdgeType::HardDepends, "app->auth", now)
            .expect("App->Auth");

        // DNS and App go Down.
        graph
            .set_node_state("DNS", NodeState::Down, None, now)
            .expect("DNS down");
        graph
            .set_node_state("App", NodeState::Down, None, now)
            .expect("App down");

        let report = graph.analyze_rca();
        let expected_supernode = "scc:[Auth,DNS]".to_owned();

        assert_eq!(
            report.root_causes,
            vec![RootCause {
                node_id: expected_supernode.clone(),
                impacted_nodes: vec!["App".to_owned()],
            }]
        );
        assert_eq!(
            report.symptoms,
            vec![Symptom {
                node_id: "App".to_owned(),
                root_cause_id: expected_supernode,
            }]
        );
        assert_eq!(graph.ensure_condensation().supernode_count(), 2);
    }

    #[test]
    fn redundant_group_suppresses_only_when_all_targets_are_down() {
        let now = Instant::now();
        let mut graph = TopologyGraph::new();

        let group = EdgeType::RedundantGroup {
            group_id: "db-cluster".to_owned(),
        };
        graph
            .upsert_static_edge_at("App", "DB1", group.clone(), "pg-primary", now)
            .expect("App->DB1");
        graph
            .upsert_static_edge_at("App", "DB2", group, "pg-replica", now)
            .expect("App->DB2");

        // Case 1: Only DB1 and App are Down; DB2 is still Ok -> App is NOT suppressed.
        graph
            .set_node_state("DB1", NodeState::Down, None, now)
            .expect("DB1 down");
        graph
            .set_node_state("App", NodeState::Down, None, now)
            .expect("App down");

        let partial_report = graph.analyze_rca();
        assert!(
            partial_report.symptoms.is_empty(),
            "App must not be suppressed while DB2 is still healthy: {partial_report:?}"
        );
        let root_ids: Vec<&str> = partial_report
            .root_causes
            .iter()
            .map(|rc| rc.node_id.as_str())
            .collect();
        assert_eq!(root_ids, vec!["App", "DB1"]);

        // Case 2: Now DB2 also goes Down -> all targets of "db-cluster" are Down -> App is suppressed.
        graph
            .set_node_state("DB2", NodeState::Down, None, now)
            .expect("DB2 down");

        let full_report = graph.analyze_rca();
        assert_eq!(full_report.symptoms.len(), 1);
        assert_eq!(full_report.symptoms[0].node_id, "App");
        assert!(
            full_report.symptoms[0].root_cause_id == "DB1"
                || full_report.symptoms[0].root_cause_id == "DB2"
        );
        assert!(
            !full_report.root_causes.iter().any(|rc| rc.node_id == "App"),
            "App should be suppressed as a symptom when all RedundantGroup targets are Down"
        );
    }

    #[test]
    fn dynamic_edge_expires_after_ttl_while_static_edge_persists() {
        let t0 = Instant::now();
        let mut graph = TopologyGraph::new();

        // Static edge between App -> Auth.
        graph
            .upsert_static_edge_at("App", "Auth", EdgeType::HardDepends, "static-cfg", t0)
            .expect("insert static");

        // Dynamic edge with same (from, to, edge_type) must NOT overwrite static edge.
        let updated = graph
            .upsert_dynamic_edge_at(
                "App",
                "Auth",
                EdgeType::HardDepends,
                Duration::from_secs(5),
                "tcp:443",
                t0,
            )
            .expect("dynamic upsert against static");
        assert!(!updated, "dynamic edge must not overwrite static edge");

        // Separate dynamic edge between App -> Cache with 10s TTL.
        let inserted = graph
            .upsert_dynamic_edge_at(
                "App",
                "Cache",
                EdgeType::SoftDepends,
                Duration::from_secs(10),
                "tcp:6379",
                t0,
            )
            .expect("insert dynamic");
        assert!(inserted);

        // Build condensation to clear dirty flag.
        let _ = graph.analyze_rca();
        assert!(!graph.is_dirty());

        // Before TTL expires (t0 + 9s): nothing pruned and dirty remains false.
        let pruned_early = graph.prune_expired_edges(t0 + Duration::from_secs(9));
        assert_eq!(pruned_early, 0);
        assert!(!graph.is_dirty());
        assert!(graph.has_edge("App", "Cache", &EdgeType::SoftDepends));
        assert!(graph.has_edge("App", "Auth", &EdgeType::HardDepends));

        // After TTL expires (t0 + 11s): dynamic edge is removed, dirty becomes true, static persists.
        let pruned_late = graph.prune_expired_edges(t0 + Duration::from_secs(11));
        assert_eq!(pruned_late, 1);
        assert!(graph.is_dirty());
        assert!(!graph.has_edge("App", "Cache", &EdgeType::SoftDepends));
        assert!(graph.has_edge("App", "Auth", &EdgeType::HardDepends));
    }

    #[test]
    fn debounce_window_consolidates_child_down_before_parent_down() {
        let t0 = Instant::now();
        let mut graph = TopologyGraph::new();

        // Child B depends on Parent A.
        graph
            .upsert_static_edge_at("B", "A", EdgeType::HardDepends, "b->a", t0)
            .expect("insert B->A");

        let mut debouncer = RcaDebouncer::new(Duration::from_secs(1)).expect("valid window");

        // Child B reports Down 200 ms BEFORE Parent A.
        debouncer.record_transition("B", NodeState::Down, None, t0);
        assert!(
            debouncer
                .flush_if_ready(&mut graph, t0 + Duration::from_millis(100))
                .expect("flush check")
                .is_none(),
            "verdict must be held while debounce window is open"
        );

        // Parent A reports Down 200 ms later.
        debouncer.record_transition("A", NodeState::Down, None, t0 + Duration::from_millis(200));
        assert!(
            debouncer
                .flush_if_ready(&mut graph, t0 + Duration::from_millis(800))
                .expect("flush check")
                .is_none(),
            "verdict must remain held until full 1s window elapses"
        );

        // Window closes at t0 + 1s: consolidated verdict isolates A as sole root cause.
        let report = debouncer
            .flush_if_ready(&mut graph, t0 + Duration::from_secs(1))
            .expect("flush ready")
            .expect("report should be emitted once window closes");

        assert_eq!(
            report.root_causes,
            vec![RootCause {
                node_id: "A".to_owned(),
                impacted_nodes: vec!["B".to_owned()],
            }]
        );
        assert_eq!(
            report.symptoms,
            vec![Symptom {
                node_id: "B".to_owned(),
                root_cause_id: "A".to_owned(),
            }]
        );
        assert!(!debouncer.has_pending());
    }
}
