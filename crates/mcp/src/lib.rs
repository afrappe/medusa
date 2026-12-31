#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::print_stdout,
        clippy::print_stderr
    )
)]

pub mod backend;
pub mod error;
pub mod protocol;
pub mod server;

pub use backend::{DiagnosticToolOutput, McpBackend};
pub use error::McpError;
pub use protocol::{
    JsonRpcError, JsonRpcRequest, JsonRpcResponse, ResourceDefinition, ResourceTemplate,
    ToolDefinition, JSONRPC_VERSION, MCP_PROTOCOL_VERSION,
};
pub use server::{
    list_resource_templates, list_resources, list_tools, McpServer, RESOURCE_INCIDENTS_ACTIVE,
    RESOURCE_NODE_SUMMARY_TEMPLATE, RESOURCE_TOPOLOGY_CURRENT, TOOL_QUERY_INFRASTRUCTURE,
    TOOL_TRACE_ROOT_CAUSE, TOOL_TRIGGER_EDGE_DIAGNOSTIC,
};

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;
    use std::time::Instant;

    use async_trait::async_trait;
    use query::{InvertedIndex, QueryEngine, QueryResult};
    use serde_json::{json, Value};
    use tokio::sync::RwLock;
    use topology::{
        EdgeType, NodeState, NodeSummary, RcaReport, RootCauseTrace, TopologyGraph,
        TopologySnapshot,
    };

    use super::*;

    struct InMemoryBackend {
        graph: RwLock<TopologyGraph>,
        index: RwLock<InvertedIndex>,
    }

    impl InMemoryBackend {
        fn sample() -> Self {
            let now = Instant::now();
            let mut graph = TopologyGraph::new();
            graph
                .upsert_static_edge_at("DNS", "Auth", EdgeType::HardDepends, "dns->auth", now)
                .expect("DNS->Auth");
            graph
                .upsert_static_edge_at("Auth", "DNS", EdgeType::HardDepends, "auth->dns", now)
                .expect("Auth->DNS");
            graph
                .upsert_static_edge_at("App", "Auth", EdgeType::HardDepends, "app->auth", now)
                .expect("App->Auth");
            graph
                .set_node_state_with_stats(
                    "DNS",
                    NodeState::Down,
                    None,
                    Some("dns:resolver".to_owned()),
                    Some("timeout".to_owned()),
                    HashMap::from([("loss_pct".to_owned(), 100.0)]),
                    now,
                )
                .expect("DNS down");
            graph
                .set_node_state("App", NodeState::Down, None, now)
                .expect("App down");
            graph.refresh_condensation();
            let index = InvertedIndex::from_graph(&graph);
            Self {
                graph: RwLock::new(graph),
                index: RwLock::new(index),
            }
        }
    }

    #[async_trait]
    impl McpBackend for InMemoryBackend {
        async fn graph_snapshot(&self) -> Result<TopologySnapshot, McpError> {
            let graph = self.graph.read().await;
            Ok(graph.snapshot())
        }

        async fn active_incidents(&self) -> Result<RcaReport, McpError> {
            let graph = self.graph.read().await;
            Ok(graph.analyze_rca_ref())
        }

        async fn node_summary(&self, node_id: &str) -> Result<NodeSummary, McpError> {
            let graph = self.graph.read().await;
            graph
                .node_summary(node_id)
                .ok_or_else(|| McpError::ResourceNotFound(format!("node://{node_id}/summary")))
        }

        async fn query_infrastructure(&self, dsl: &str) -> Result<QueryResult, McpError> {
            let graph = self.graph.read().await;
            let index = self.index.read().await;
            Ok(QueryEngine::default().execute(dsl, &graph, &index)?)
        }

        async fn trace_root_cause(&self, node_id: &str) -> Result<RootCauseTrace, McpError> {
            let graph = self.graph.read().await;
            graph
                .trace_root_cause(node_id)
                .ok_or_else(|| McpError::ResourceNotFound(node_id.to_owned()))
        }

        async fn trigger_edge_diagnostic(
            &self,
            node_id: &str,
            plugin_name: &str,
            _args_json: Option<String>,
        ) -> Result<DiagnosticToolOutput, McpError> {
            Ok(DiagnosticToolOutput {
                request_id: "mock-req-1".to_owned(),
                node_id: node_id.to_owned(),
                plugin_name: plugin_name.to_owned(),
                success: true,
                payload: json!({"status": "ok"}),
            })
        }
    }

    async fn rpc(server: &McpServer<InMemoryBackend>, payload: Value) -> Value {
        let raw = server
            .handle_json_line(&payload.to_string())
            .await
            .expect("expected JSON-RPC response");
        serde_json::from_str(&raw).expect("valid JSON response")
    }

    #[tokio::test]
    async fn full_mcp_jsonrpc_lifecycle_resources_and_tools() {
        let server = McpServer::new(Arc::new(InMemoryBackend::sample()));

        // 1. initialize
        let init = rpc(
            &server,
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}}),
        )
        .await;
        assert_eq!(init["result"]["protocolVersion"], MCP_PROTOCOL_VERSION);
        assert_eq!(init["result"]["serverInfo"]["name"], "medusa-core-server");

        // Notification produces no response.
        assert!(server
            .handle_json_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
            .await
            .is_none());

        // 2. resources/list
        let res_list = rpc(
            &server,
            json!({"jsonrpc": "2.0", "id": 2, "method": "resources/list"}),
        )
        .await;
        let uris: Vec<&str> = res_list["result"]["resources"]
            .as_array()
            .expect("resources array")
            .iter()
            .filter_map(|r| r["uri"].as_str())
            .collect();
        assert!(uris.contains(&RESOURCE_TOPOLOGY_CURRENT));
        assert!(uris.contains(&RESOURCE_INCIDENTS_ACTIVE));

        // 3. resources/read -> state://incidents/active
        let incidents = rpc(
            &server,
            json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "resources/read",
                "params": { "uri": RESOURCE_INCIDENTS_ACTIVE }
            }),
        )
        .await;
        let text = incidents["result"]["contents"][0]["text"]
            .as_str()
            .expect("incidents JSON text");
        let report: RcaReport = serde_json::from_str(text).expect("parse RcaReport");
        assert_eq!(report.root_causes.len(), 1);
        assert_eq!(report.root_causes[0].node_id, "scc:[Auth,DNS]");
        assert_eq!(report.symptoms.len(), 1);
        assert_eq!(report.symptoms[0].node_id, "App");

        // 4. resources/read -> node://DNS/summary
        let dns_summary = rpc(
            &server,
            json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "resources/read",
                "params": { "uri": "node://DNS/summary" }
            }),
        )
        .await;
        let summary: NodeSummary = serde_json::from_str(
            dns_summary["result"]["contents"][0]["text"]
                .as_str()
                .expect("summary text"),
        )
        .expect("parse NodeSummary");
        assert_eq!(summary.node_id, "DNS");
        assert!(summary.in_cycle);
        assert_eq!(summary.last_summary_stats.get("loss_pct"), Some(&100.0));

        // 5. tools/list
        let tools_list = rpc(
            &server,
            json!({"jsonrpc": "2.0", "id": 5, "method": "tools/list"}),
        )
        .await;
        let tool_names: Vec<&str> = tools_list["result"]["tools"]
            .as_array()
            .expect("tools array")
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert!(tool_names.contains(&TOOL_QUERY_INFRASTRUCTURE));
        assert!(tool_names.contains(&TOOL_TRACE_ROOT_CAUSE));
        assert!(tool_names.contains(&TOOL_TRIGGER_EDGE_DIAGNOSTIC));

        // 6. tools/call -> query_infrastructure
        let query_call = rpc(
            &server,
            json!({
                "jsonrpc": "2.0",
                "id": 6,
                "method": "tools/call",
                "params": {
                    "name": TOOL_QUERY_INFRASTRUCTURE,
                    "arguments": { "dsl": "FIND nodes WHERE state == \"DOWN\" AND in_cycle == true" }
                }
            }),
        )
        .await;
        assert_eq!(query_call["result"]["isError"], false);
        let q_res: QueryResult = serde_json::from_str(
            query_call["result"]["content"][0]["text"]
                .as_str()
                .expect("query text"),
        )
        .expect("parse QueryResult");
        let QueryResult::Nodes { nodes, .. } = q_res else {
            panic!("expected Nodes result");
        };
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].node_id, "DNS");

        // 7. tools/call -> trace_root_cause
        let trace_call = rpc(
            &server,
            json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {
                    "name": TOOL_TRACE_ROOT_CAUSE,
                    "arguments": { "node_id": "App" }
                }
            }),
        )
        .await;
        assert_eq!(trace_call["result"]["isError"], false);
        let trace: RootCauseTrace = serde_json::from_str(
            trace_call["result"]["content"][0]["text"]
                .as_str()
                .expect("trace text"),
        )
        .expect("parse RootCauseTrace");
        assert_eq!(trace.node_id, "App");
        assert!(!trace.in_cycle);
        assert_eq!(trace.root_causes, vec!["scc:[Auth,DNS]".to_owned()]);
        assert_eq!(
            trace.causal_chain,
            vec!["App".to_owned(), "scc:[Auth,DNS]".to_owned()]
        );
    }
}
