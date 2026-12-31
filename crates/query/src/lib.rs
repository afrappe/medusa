#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::print_stdout,
        clippy::print_stderr
    )
)]

pub mod ast;
pub mod error;
pub mod evaluator;
pub mod index;
pub mod lexer;
pub mod parser;

pub use ast::{CompareOp, EqualityOp, Expr, Predicate, Query};
pub use error::QueryError;
pub use evaluator::{
    NodeMatch, QueryEngine, QueryLimits, QueryResult, DEFAULT_MAX_RESULT_LIMIT,
    DEFAULT_RESULT_LIMIT,
};
pub use index::InvertedIndex;
pub use parser::{parse_query, DEFAULT_MAX_RECURSION_DEPTH};

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::Instant;

    use topology::{EdgeType, NodeState, TopologyGraph};

    use super::*;

    fn build_sample_graph_with_cycle() -> TopologyGraph {
        let now = Instant::now();
        let mut graph = TopologyGraph::new();

        // Cycle: DNS <-> Auth
        graph
            .upsert_static_edge_at("DNS", "Auth", EdgeType::HardDepends, "dns->auth", now)
            .expect("DNS->Auth");
        graph
            .upsert_static_edge_at("Auth", "DNS", EdgeType::HardDepends, "auth->dns", now)
            .expect("Auth->DNS");

        // Downstream dependents: App1 -> Auth, App2 -> Auth, Worker -> App1
        graph
            .upsert_static_edge_at("App1", "Auth", EdgeType::HardDepends, "app1->auth", now)
            .expect("App1->Auth");
        graph
            .upsert_static_edge_at("App2", "Auth", EdgeType::HardDepends, "app2->auth", now)
            .expect("App2->Auth");
        graph
            .upsert_static_edge_at("Worker", "App1", EdgeType::HardDepends, "worker->app1", now)
            .expect("Worker->App1");

        graph
            .upsert_node(
                "DNS",
                Some(NodeState::Down),
                None,
                Some(HashMap::from([("site".to_owned(), "cdmx".to_owned())])),
                now,
            )
            .expect("upsert DNS");
        graph
            .upsert_node(
                "Auth",
                Some(NodeState::Ok),
                None,
                Some(HashMap::from([("site".to_owned(), "cdmx".to_owned())])),
                now,
            )
            .expect("upsert Auth");
        graph
            .upsert_node(
                "App1",
                Some(NodeState::Down),
                None,
                Some(HashMap::from([("tier".to_owned(), "web".to_owned())])),
                now,
            )
            .expect("upsert App1");
        graph
            .upsert_node(
                "App2",
                Some(NodeState::Ok),
                None,
                Some(HashMap::from([("tier".to_owned(), "web".to_owned())])),
                now,
            )
            .expect("upsert App2");
        graph
            .upsert_node("Worker", Some(NodeState::Down), None, None, now)
            .expect("upsert Worker");

        graph.refresh_condensation();
        graph
    }

    #[test]
    fn parser_respects_precedence_and_supports_all_find_commands() {
        // `A OR B AND C` must parse as `A OR (B AND C)`.
        let q = parse_query(
            r#"FIND nodes WHERE state == "DOWN" OR label.tier == "web" AND impact_count > 2 LIMIT 10"#,
            DEFAULT_MAX_RECURSION_DEPTH,
        )
        .expect("parse precedence query");

        let Query::FindNodes {
            filter: Some(expr),
            limit: Some(10),
        } = q
        else {
            panic!("expected FindNodes with filter and limit");
        };

        assert!(
            matches!(expr, Expr::Or(_, ref rhs) if matches!(rhs.as_ref(), Expr::And(_, _))),
            "AND must bind tighter than OR, got {expr:?}"
        );

        // Parentheses override precedence: `(A OR B) AND NOT in_cycle == true`.
        let q_paren = parse_query(
            r#"FIND nodes WHERE (state == "DOWN" OR state == "DEGRADED") AND NOT in_cycle == true"#,
            DEFAULT_MAX_RECURSION_DEPTH,
        )
        .expect("parse parenthesized query");
        let Query::FindNodes {
            filter: Some(expr_paren),
            ..
        } = q_paren
        else {
            panic!("expected FindNodes");
        };
        assert!(
            matches!(
                expr_paren,
                Expr::And(ref lhs, ref rhs)
                    if matches!(lhs.as_ref(), Expr::Or(_, _))
                        && matches!(rhs.as_ref(), Expr::Not(_))
            ),
            "parentheses must group OR inside AND, got {expr_paren:?}"
        );

        // All other FIND commands parse cleanly.
        assert_eq!(
            parse_query(r#"FIND impacted BY "DNS""#, DEFAULT_MAX_RECURSION_DEPTH)
                .expect("impacted"),
            Query::FindImpacted {
                node_id: "DNS".to_owned(),
                limit: None,
            }
        );
        assert_eq!(
            parse_query(
                r#"FIND path FROM "Worker" TO "DNS""#,
                DEFAULT_MAX_RECURSION_DEPTH
            )
            .expect("path"),
            Query::FindPath {
                from: "Worker".to_owned(),
                to: "DNS".to_owned(),
            }
        );
        assert_eq!(
            parse_query("FIND root_causes", DEFAULT_MAX_RECURSION_DEPTH).expect("root_causes"),
            Query::FindRootCauses { limit: None }
        );
    }

    #[test]
    fn parser_reports_line_and_column_errors_and_guards_recursion_depth() {
        let bad = "FIND nodes\nWHERE state == \"UNKNOWN\"";
        let err = parse_query(bad, DEFAULT_MAX_RECURSION_DEPTH)
            .expect_err("invalid state must fail without panicking");
        assert!(
            matches!(
                err,
                QueryError::Syntax {
                    line: 2,
                    column: 16,
                    ..
                }
            ),
            "expected line 2 col 16 syntax error, got {err:?}"
        );

        let deeply_nested = format!(
            "FIND nodes WHERE {}state == \"DOWN\"{}",
            "(".repeat(40),
            ")".repeat(40)
        );
        let depth_err =
            parse_query(&deeply_nested, 8).expect_err("deeply nested query must hit recursion cap");
        assert!(matches!(
            depth_err,
            QueryError::MaxRecursionDepth { max_depth: 8, .. }
        ));
    }

    #[test]
    fn evaluator_and_inverted_indexes_handle_cycles_impact_and_paths() {
        let graph = build_sample_graph_with_cycle();
        let index = InvertedIndex::from_graph(&graph);
        let engine = QueryEngine::default();

        // 1. `FIND nodes WHERE state == "DOWN" AND impact_count > 1`:
        //    - DNS is DOWN and impacts [App1, App2, Auth, Worker] (4 > 1) -> MATCH
        //    - App1 is DOWN and impacts [Worker] (1, not > 1) -> excluded
        //    - Worker is DOWN and impacts [] (0) -> excluded
        let res = engine
            .execute(
                r#"FIND nodes WHERE state == "DOWN" AND impact_count > 1"#,
                &graph,
                &index,
            )
            .expect("execute filter query");
        let QueryResult::Nodes {
            total_matched,
            nodes,
            ..
        } = res
        else {
            panic!("expected Nodes result");
        };
        assert_eq!(total_matched, 1);
        assert_eq!(nodes[0].node_id, "DNS");
        assert!(nodes[0].in_cycle);
        assert_eq!(nodes[0].impact_count, 4);

        // 2. `FIND impacted BY "DNS"` traverses Tarjan SCC without infinite loops.
        let impacted = engine
            .execute(r#"FIND impacted BY "DNS""#, &graph, &index)
            .expect("execute impacted query");
        assert_eq!(
            impacted,
            QueryResult::Impacted {
                source_node_id: "DNS".to_owned(),
                total_impacted: 4,
                impacted_nodes: vec![
                    "App1".to_owned(),
                    "App2".to_owned(),
                    "Auth".to_owned(),
                    "Worker".to_owned(),
                ],
            }
        );

        // 3. `FIND path FROM "Worker" TO "DNS"` finds shortest path across cycle boundary.
        let path = engine
            .execute(r#"FIND path FROM "Worker" TO "DNS""#, &graph, &index)
            .expect("execute path query");
        assert_eq!(
            path,
            QueryResult::Path {
                from: "Worker".to_owned(),
                to: "DNS".to_owned(),
                found: true,
                path: vec![
                    "Worker".to_owned(),
                    "App1".to_owned(),
                    "Auth".to_owned(),
                    "DNS".to_owned(),
                ],
            }
        );

        // 4. `FIND root_causes` returns active Tarjan SCC RCA verdict.
        let rca = engine
            .execute("FIND root_causes", &graph, &index)
            .expect("execute root_causes query");
        let QueryResult::RootCauses { report } = rca else {
            panic!("expected RootCauses result");
        };
        assert_eq!(report.root_causes.len(), 1);
        assert_eq!(report.root_causes[0].node_id, "scc:[Auth,DNS]");
        assert_eq!(
            report.root_causes[0].impacted_nodes,
            vec!["App1".to_owned(), "Worker".to_owned()]
        );
    }
}
