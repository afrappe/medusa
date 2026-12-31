use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use mcp::{DiagnosticToolOutput, McpBackend, McpError};
use query::{QueryEngine, QueryLimits, QueryResult};
use serde_json::Value;
use topology::{NodeSummary, RcaReport, RootCauseTrace, TopologySnapshot};

use crate::engine::SharedTopology;
use crate::error::ServerError;
use crate::router::{AgentSessionRegistry, DEFAULT_DIAGNOSTIC_TIMEOUT};

/// Bridges the MCP server directly to the live `TopologyEngine` (under `RwLock::read()`)
/// and connected `AgentSessionRegistry` for remote diagnostics.
pub struct CoreMcpBackend {
    topology: SharedTopology,
    sessions: Arc<AgentSessionRegistry>,
    query_engine: QueryEngine,
    diagnostic_timeout: Duration,
}

impl CoreMcpBackend {
    pub fn new(
        topology: SharedTopology,
        sessions: Arc<AgentSessionRegistry>,
        diagnostic_timeout: Duration,
    ) -> Self {
        Self {
            topology,
            sessions,
            query_engine: QueryEngine::new(QueryLimits::default()),
            diagnostic_timeout: if diagnostic_timeout.is_zero() {
                DEFAULT_DIAGNOSTIC_TIMEOUT
            } else {
                diagnostic_timeout
            },
        }
    }
}

#[async_trait]
impl McpBackend for CoreMcpBackend {
    async fn graph_snapshot(&self) -> Result<TopologySnapshot, McpError> {
        let state = self.topology.read().await;
        Ok(state.graph.snapshot())
    }

    async fn active_incidents(&self) -> Result<RcaReport, McpError> {
        let state = self.topology.read().await;
        Ok(state.graph.analyze_rca_ref())
    }

    async fn node_summary(&self, node_id: &str) -> Result<NodeSummary, McpError> {
        let state = self.topology.read().await;
        state
            .graph
            .node_summary(node_id)
            .ok_or_else(|| McpError::ResourceNotFound(format!("node://{node_id}/summary")))
    }

    async fn query_infrastructure(&self, dsl: &str) -> Result<QueryResult, McpError> {
        let state = self.topology.read().await;
        Ok(self.query_engine.execute(dsl, &state.graph, &state.index)?)
    }

    async fn trace_root_cause(&self, node_id: &str) -> Result<RootCauseTrace, McpError> {
        let state = self.topology.read().await;
        state
            .graph
            .trace_root_cause(node_id)
            .ok_or_else(|| McpError::ResourceNotFound(format!("node '{node_id}' not found")))
    }

    async fn trigger_edge_diagnostic(
        &self,
        node_id: &str,
        plugin_name: &str,
        args_json: Option<String>,
    ) -> Result<DiagnosticToolOutput, McpError> {
        let args_bytes = args_json.unwrap_or_else(|| "{}".to_owned()).into_bytes();

        let result = self
            .sessions
            .dispatch_diagnostic(node_id, plugin_name, args_bytes, self.diagnostic_timeout)
            .await
            .map_err(|err| match err {
                ServerError::DiagnosticTimeout { .. } => {
                    McpError::DiagnosticTimeout(err.to_string())
                }
                other => McpError::DiagnosticFailed(other.to_string()),
            })?;

        let payload: Value = if result.payload_json.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&result.payload_json).unwrap_or_else(|_| {
                Value::String(String::from_utf8_lossy(&result.payload_json).into_owned())
            })
        };

        Ok(DiagnosticToolOutput {
            request_id: result.request_id,
            node_id: node_id.to_owned(),
            plugin_name: plugin_name.to_owned(),
            success: result.success,
            payload,
        })
    }
}
