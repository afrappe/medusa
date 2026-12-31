use std::sync::Arc;

use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};
use tracing::{debug, warn};

use crate::backend::McpBackend;
use crate::error::McpError;
use crate::protocol::{
    JsonRpcRequest, JsonRpcResponse, ResourceDefinition, ResourceTemplate, ToolDefinition,
    ERR_INTERNAL, ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, ERR_PARSE,
    JSONRPC_VERSION, MCP_PROTOCOL_VERSION,
};

pub const RESOURCE_TOPOLOGY_CURRENT: &str = "topology://graph/current";
pub const RESOURCE_INCIDENTS_ACTIVE: &str = "state://incidents/active";
pub const RESOURCE_NODE_SUMMARY_TEMPLATE: &str = "node://{id}/summary";

pub const TOOL_QUERY_INFRASTRUCTURE: &str = "query_infrastructure";
pub const TOOL_TRACE_ROOT_CAUSE: &str = "trace_root_cause";
pub const TOOL_TRIGGER_EDGE_DIAGNOSTIC: &str = "trigger_edge_diagnostic";

/// Transport-agnostic Model Context Protocol (MCP) JSON-RPC 2.0 server.
/// Supports `stdio` natively and exposes `handle_request` / `handle_json_line` for SSE over HTTP/2.
pub struct McpServer<B: McpBackend> {
    backend: Arc<B>,
}

impl<B: McpBackend> Clone for McpServer<B> {
    fn clone(&self) -> Self {
        Self {
            backend: Arc::clone(&self.backend),
        }
    }
}

impl<B: McpBackend> McpServer<B> {
    pub fn new(backend: Arc<B>) -> Self {
        Self { backend }
    }

    /// Processes a single JSON-RPC 2.0 payload string and returns the serialized JSON response
    /// (`None` for valid JSON-RPC notifications without an `id`).
    pub async fn handle_json_line(&self, line: &str) -> Option<String> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }

        let req: JsonRpcRequest = match serde_json::from_str(trimmed) {
            Ok(req) => req,
            Err(err) => {
                let resp = JsonRpcResponse::err(
                    Value::Null,
                    ERR_PARSE,
                    format!("failed to parse JSON-RPC request: {err}"),
                );
                return serde_json::to_string(&resp).ok();
            }
        };

        let resp = self.handle_request(req).await?;
        serde_json::to_string(&resp).ok()
    }

    /// Dispatches a parsed JSON-RPC 2.0 MCP request (reusable for both `stdio` and HTTP/2 SSE).
    pub async fn handle_request(&self, req: JsonRpcRequest) -> Option<JsonRpcResponse> {
        if req.jsonrpc != JSONRPC_VERSION {
            let id = req.id.unwrap_or(Value::Null);
            return Some(JsonRpcResponse::err(
                id,
                ERR_INVALID_REQUEST,
                format!("unsupported jsonrpc version '{}'", req.jsonrpc),
            ));
        }

        // Notifications have no `id` and must not produce a response.
        let Some(id) = req.id else {
            debug!(method = %req.method, "received MCP notification");
            return None;
        };

        debug!(method = %req.method, "handling MCP request");

        let response = match req.method.as_str() {
            "initialize" => JsonRpcResponse::ok(
                id,
                json!({
                    "protocolVersion": MCP_PROTOCOL_VERSION,
                    "capabilities": {
                        "resources": { "subscribe": false, "listChanged": false },
                        "tools": { "listChanged": false }
                    },
                    "serverInfo": {
                        "name": "medusa-core-server",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }),
            ),
            "ping" => JsonRpcResponse::ok(id, json!({})),
            "resources/list" => {
                let resources = list_resources();
                JsonRpcResponse::ok(id, json!({ "resources": resources }))
            }
            "resources/templates/list" => {
                let templates = list_resource_templates();
                JsonRpcResponse::ok(id, json!({ "resourceTemplates": templates }))
            }
            "resources/read" => self.handle_resource_read(id, req.params).await,
            "tools/list" => {
                let tools = list_tools();
                JsonRpcResponse::ok(id, json!({ "tools": tools }))
            }
            "tools/call" => self.handle_tool_call(id, req.params).await,
            other => JsonRpcResponse::err(
                id,
                ERR_METHOD_NOT_FOUND,
                format!("unknown MCP method '{other}'"),
            ),
        };

        Some(response)
    }

    /// Runs the MCP server over newline-delimited JSON-RPC `stdio` (or any `AsyncBufRead`/`AsyncWrite`).
    pub async fn run_stdio<R, W>(&self, mut reader: R, mut writer: W) -> Result<(), McpError>
    where
        R: AsyncBufRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let mut line = String::new();
        loop {
            line.clear();
            let bytes_read = reader.read_line(&mut line).await?;
            if bytes_read == 0 {
                debug!("MCP stdio input reached EOF");
                break;
            }

            if let Some(reply) = self.handle_json_line(&line).await {
                writer.write_all(reply.as_bytes()).await?;
                writer.write_all(b"\n").await?;
                writer.flush().await?;
            }
        }
        Ok(())
    }

    async fn handle_resource_read(&self, id: Value, params: Option<Value>) -> JsonRpcResponse {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct ReadParams {
            uri: String,
        }

        let Some(raw_params) = params else {
            return JsonRpcResponse::err(
                id,
                ERR_INVALID_PARAMS,
                "missing params for resources/read",
            );
        };

        let parsed: ReadParams = match serde_json::from_value(raw_params) {
            Ok(p) => p,
            Err(err) => {
                return JsonRpcResponse::err(
                    id,
                    ERR_INVALID_PARAMS,
                    format!("invalid resources/read params: {err}"),
                );
            }
        };

        let payload_result: Result<Value, McpError> = match parsed.uri.as_str() {
            RESOURCE_TOPOLOGY_CURRENT => self
                .backend
                .graph_snapshot()
                .await
                .and_then(serialize_value),
            RESOURCE_INCIDENTS_ACTIVE => self
                .backend
                .active_incidents()
                .await
                .and_then(serialize_value),
            uri => {
                if let Some(node_id) = parse_node_summary_uri(uri) {
                    self.backend
                        .node_summary(node_id)
                        .await
                        .and_then(serialize_value)
                } else {
                    Err(McpError::ResourceNotFound(uri.to_owned()))
                }
            }
        };

        match payload_result {
            Ok(json_val) => match serde_json::to_string(&json_val) {
                Ok(text) => JsonRpcResponse::ok(
                    id,
                    json!({
                        "contents": [{
                            "uri": parsed.uri,
                            "mimeType": "application/json",
                            "text": text
                        }]
                    }),
                ),
                Err(err) => JsonRpcResponse::err(id, ERR_INTERNAL, err.to_string()),
            },
            Err(err) => map_mcp_error_to_rpc(id, err),
        }
    }

    async fn handle_tool_call(&self, id: Value, params: Option<Value>) -> JsonRpcResponse {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct CallParams {
            name: String,
            #[serde(default)]
            arguments: Value,
        }

        let Some(raw_params) = params else {
            return JsonRpcResponse::err(id, ERR_INVALID_PARAMS, "missing params for tools/call");
        };

        let parsed: CallParams = match serde_json::from_value(raw_params) {
            Ok(p) => p,
            Err(err) => {
                return JsonRpcResponse::err(
                    id,
                    ERR_INVALID_PARAMS,
                    format!("invalid tools/call params: {err}"),
                );
            }
        };

        let args = if parsed.arguments.is_null() {
            json!({})
        } else {
            parsed.arguments
        };

        match parsed.name.as_str() {
            TOOL_QUERY_INFRASTRUCTURE => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct QueryArgs {
                    dsl: String,
                }
                let q_args: QueryArgs = match serde_json::from_value(args) {
                    Ok(a) => a,
                    Err(err) => {
                        return JsonRpcResponse::err(
                            id,
                            ERR_INVALID_PARAMS,
                            format!("invalid arguments for {TOOL_QUERY_INFRASTRUCTURE}: {err}"),
                        );
                    }
                };
                match self.backend.query_infrastructure(&q_args.dsl).await {
                    Ok(res) => tool_json_ok(id, res),
                    Err(err) => tool_domain_error(id, err),
                }
            }
            TOOL_TRACE_ROOT_CAUSE => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct TraceArgs {
                    node_id: String,
                }
                let t_args: TraceArgs = match serde_json::from_value(args) {
                    Ok(a) => a,
                    Err(err) => {
                        return JsonRpcResponse::err(
                            id,
                            ERR_INVALID_PARAMS,
                            format!("invalid arguments for {TOOL_TRACE_ROOT_CAUSE}: {err}"),
                        );
                    }
                };
                match self.backend.trace_root_cause(&t_args.node_id).await {
                    Ok(trace) => tool_json_ok(id, trace),
                    Err(err) => tool_domain_error(id, err),
                }
            }
            TOOL_TRIGGER_EDGE_DIAGNOSTIC => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct DiagArgs {
                    node_id: String,
                    plugin_name: String,
                    #[serde(default)]
                    args_json: Option<String>,
                }
                let d_args: DiagArgs = match serde_json::from_value(args) {
                    Ok(a) => a,
                    Err(err) => {
                        return JsonRpcResponse::err(
                            id,
                            ERR_INVALID_PARAMS,
                            format!("invalid arguments for {TOOL_TRIGGER_EDGE_DIAGNOSTIC}: {err}"),
                        );
                    }
                };
                match self
                    .backend
                    .trigger_edge_diagnostic(&d_args.node_id, &d_args.plugin_name, d_args.args_json)
                    .await
                {
                    Ok(output) => tool_json_ok(id, output),
                    Err(err) => tool_domain_error(id, err),
                }
            }
            unknown => JsonRpcResponse::err(
                id,
                ERR_METHOD_NOT_FOUND,
                format!("unknown MCP tool '{unknown}'"),
            ),
        }
    }
}

pub fn list_resources() -> Vec<ResourceDefinition> {
    vec![
        ResourceDefinition {
            uri: RESOURCE_TOPOLOGY_CURRENT.to_owned(),
            name: "Current Topology Graph".to_owned(),
            description:
                "Live snapshot of nodes, operational states, 2D SpatialPositions, edges, and Tarjan SCC supernodes."
                    .to_owned(),
            mime_type: "application/json".to_owned(),
        },
        ResourceDefinition {
            uri: RESOURCE_INCIDENTS_ACTIVE.to_owned(),
            name: "Active RCA Incidents".to_owned(),
            description:
                "Current Root Cause Analysis verdict listing active root causes and suppressed symptoms."
                    .to_owned(),
            mime_type: "application/json".to_owned(),
        },
    ]
}

pub fn list_resource_templates() -> Vec<ResourceTemplate> {
    vec![ResourceTemplate {
        uri_template: RESOURCE_NODE_SUMMARY_TEMPLATE.to_owned(),
        name: "Node Summary".to_owned(),
        description:
            "Detailed summary for a single node: state, latest summary stats, labels, and direct/transitive dependencies."
                .to_owned(),
        mime_type: "application/json".to_owned(),
    }]
}

pub fn list_tools() -> Vec<ToolDefinition> {
    vec![
        ToolDefinition {
            name: TOOL_QUERY_INFRASTRUCTURE.to_owned(),
            description:
                "Execute a Medusa DSL query against the live in-memory topology graph and inverted indexes."
                    .to_owned(),
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["dsl"],
                "properties": {
                    "dsl": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Medusa DSL query (e.g. FIND nodes WHERE state == \"DOWN\" AND impact_count > 1)"
                    }
                }
            }),
        },
        ToolDefinition {
            name: TOOL_TRACE_ROOT_CAUSE.to_owned(),
            description:
                "Walk the Tarjan SCC condensation DAG upward from node_id to return the full causal chain and cycle membership."
                    .to_owned(),
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["node_id"],
                "properties": {
                    "node_id": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Target node identifier to trace."
                    }
                }
            }),
        },
        ToolDefinition {
            name: TOOL_TRIGGER_EDGE_DIAGNOSTIC.to_owned(),
            description:
                "Dispatch an on-demand DiagnosticCommand over mTLS gRPC to a connected edge-agent WASM plugin and await its DiagnosticResult."
                    .to_owned(),
            input_schema: json!({
                "type": "object",
                "additionalProperties": false,
                "required": ["node_id", "plugin_name"],
                "properties": {
                    "node_id": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Authenticated edge-agent node_id (from X.509 SAN)."
                    },
                    "plugin_name": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Name of the signed WASM plugin to invoke on the agent."
                    },
                    "args_json": {
                        "type": "string",
                        "description": "Optional JSON-encoded argument payload forwarded to run-diagnostic."
                    }
                }
            }),
        },
    ]
}

fn parse_node_summary_uri(uri: &str) -> Option<&str> {
    let rest = uri.strip_prefix("node://")?;
    let node_id = rest.strip_suffix("/summary")?;
    if node_id.is_empty() || node_id.contains('/') {
        return None;
    }
    Some(node_id)
}

fn serialize_value<T: serde::Serialize>(val: T) -> Result<Value, McpError> {
    serde_json::to_value(val).map_err(|err| McpError::Internal(err.to_string()))
}

fn tool_json_ok<T: serde::Serialize>(id: Value, value: T) -> JsonRpcResponse {
    match serde_json::to_string(&value) {
        Ok(text) => JsonRpcResponse::ok(
            id,
            json!({
                "content": [{
                    "type": "text",
                    "text": text
                }],
                "isError": false
            }),
        ),
        Err(err) => JsonRpcResponse::err(id, ERR_INTERNAL, err.to_string()),
    }
}

fn tool_domain_error(id: Value, err: McpError) -> JsonRpcResponse {
    warn!(error = %err, "MCP tool returned domain error");
    JsonRpcResponse::ok(
        id,
        json!({
            "content": [{
                "type": "text",
                "text": err.to_string()
            }],
            "isError": true
        }),
    )
}

fn map_mcp_error_to_rpc(id: Value, err: McpError) -> JsonRpcResponse {
    match err {
        McpError::InvalidParams(msg) => JsonRpcResponse::err(id, ERR_INVALID_PARAMS, msg),
        McpError::ResourceNotFound(msg) => {
            JsonRpcResponse::err(id, ERR_INVALID_PARAMS, format!("resource not found: {msg}"))
        }
        McpError::ToolNotFound(msg) => JsonRpcResponse::err(id, ERR_METHOD_NOT_FOUND, msg),
        other => JsonRpcResponse::err(id, ERR_INTERNAL, other.to_string()),
    }
}
