use async_trait::async_trait;
use query::QueryResult;
use serde::{Deserialize, Serialize};
use topology::{NodeSummary, RcaReport, RootCauseTrace, TopologySnapshot};

use crate::error::McpError;

/// Structured result returned by the `trigger_edge_diagnostic` MCP tool.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiagnosticToolOutput {
    pub request_id: String,
    pub node_id: String,
    pub plugin_name: String,
    pub success: bool,
    pub payload: serde_json::Value,
}

/// Decoupled backend trait implemented by `core-server` (and mock backends in unit tests).
#[async_trait]
pub trait McpBackend: Send + Sync {
    async fn graph_snapshot(&self) -> Result<TopologySnapshot, McpError>;
    async fn active_incidents(&self) -> Result<RcaReport, McpError>;
    async fn node_summary(&self, node_id: &str) -> Result<NodeSummary, McpError>;
    async fn query_infrastructure(&self, dsl: &str) -> Result<QueryResult, McpError>;
    async fn trace_root_cause(&self, node_id: &str) -> Result<RootCauseTrace, McpError>;
    async fn trigger_edge_diagnostic(
        &self,
        node_id: &str,
        plugin_name: &str,
        args_json: Option<String>,
    ) -> Result<DiagnosticToolOutput, McpError>;
}
