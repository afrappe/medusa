use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use core_server::engine::spawn_topology_engine;
use core_server::mcp_bridge::CoreMcpBackend;
use core_server::{start_server, ServerConfig};
use edge_agent::tls::{connect_telemetry_client, AgentTlsConfig};
use mcp::{DiagnosticToolOutput, McpServer, TOOL_TRIGGER_EDGE_DIAGNOSTIC};
use proto::agent_frame::Payload as AgentPayload;
use proto::server_frame::Payload as ServerPayload;
use proto::{AgentFrame, AgentHello, DiagnosticResult};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;

static CERT_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempCertDir {
    path: PathBuf,
}

impl TempCertDir {
    fn generate() -> Self {
        let id = CERT_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "medusa-mcp-diag-test-{}-{}",
            std::process::id(),
            id
        ));

        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("resolve repo root");
        let script = repo_root.join("scripts/gen-dev-certs.sh");

        let output = Command::new("bash")
            .arg(&script)
            .arg(&dir)
            .output()
            .expect("execute gen-dev-certs.sh");

        assert!(
            output.status.success(),
            "gen-dev-certs.sh failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Self { path: dir }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }
}

impl Drop for TempCertDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn ephemeral_addr() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
}

#[tokio::test]
async fn trigger_edge_diagnostic_dispatches_command_over_mtls_and_returns_result() {
    let certs = TempCertDir::generate();

    let (server, ingest_rx) = start_server(ServerConfig::new(
        ephemeral_addr(),
        certs.file("ca.crt"),
        certs.file("server.crt"),
        certs.file("server.key"),
    ))
    .await
    .expect("start core-server");
    let server_uri = format!("https://127.0.0.1:{}", server.local_addr.port());

    let engine = spawn_topology_engine(
        ingest_rx,
        Duration::from_millis(200),
        Duration::from_secs(5),
        None,
    )
    .expect("start topology engine");

    let backend = Arc::new(CoreMcpBackend::new(
        Arc::clone(&engine.topology),
        Arc::clone(&server.sessions),
        Duration::from_secs(3),
    ));
    let mcp_server = McpServer::new(backend);

    // Connect an authenticated mTLS test agent ("agent-01") that answers DiagnosticCommand.
    let agent_tls = AgentTlsConfig {
        server_name: "localhost".to_owned(),
        ca_cert_path: certs.file("ca.crt"),
        client_cert_path: certs.file("agent-01.crt"),
        client_key_path: certs.file("agent-01.key"),
    };
    let mut client = connect_telemetry_client(&server_uri, &agent_tls)
        .await
        .expect("agent mTLS connect");

    let (agent_tx, agent_rx) = mpsc::channel::<AgentFrame>(16);
    agent_tx
        .send(AgentFrame {
            sequence_id: 1,
            timestamp_unix_ms: 1_700_000_000_000,
            payload: Some(AgentPayload::Hello(AgentHello {
                agent_version: "0.1.0-test".to_owned(),
                config_sha256: "sha256-test".to_owned(),
                labels: HashMap::new(),
                position: None,
            })),
        })
        .await
        .expect("send AgentHello");

    let response = client
        .connect(ReceiverStream::new(agent_rx))
        .await
        .expect("open bidirectional stream");
    let mut inbound = response.into_inner();

    // Wait for Hello ACK so we know the session is registered in AgentSessionRegistry.
    let ack = tokio::time::timeout(Duration::from_secs(5), inbound.next())
        .await
        .expect("hello ack timeout")
        .expect("stream item")
        .expect("ack ok");
    assert_eq!(ack.ack_sequence_id, 1);

    // Spawn the test agent's diagnostic handler loop.
    let reply_tx = agent_tx.clone();
    let agent_loop = tokio::spawn(async move {
        while let Some(Ok(frame)) = inbound.next().await {
            if let Some(ServerPayload::DiagnosticCmd(cmd)) = frame.payload {
                let diag_payload = serde_json::to_vec(&json!({
                    "plugin": cmd.plugin_name,
                    "echo_args": String::from_utf8_lossy(&cmd.args_json),
                    "rtt_ms": 11
                }))
                .expect("serialize diagnostic payload");

                let _ = reply_tx
                    .send(AgentFrame {
                        sequence_id: 2,
                        timestamp_unix_ms: 1_700_000_000_100,
                        payload: Some(AgentPayload::DiagnosticResult(DiagnosticResult {
                            request_id: cmd.request_id,
                            success: true,
                            payload_json: diag_payload,
                        })),
                    })
                    .await;
                break;
            }
        }
    });

    // Invoke `trigger_edge_diagnostic` over the MCP stdio JSON-RPC duplex transport!
    let (mut client_io, server_io) = tokio::io::duplex(4096);
    let (server_read, server_write) = tokio::io::split(server_io);
    let stdio_task = {
        let srv = mcp_server.clone();
        tokio::spawn(async move {
            srv.run_stdio(BufReader::new(server_read), server_write)
                .await
                .expect("stdio loop exits cleanly on EOF");
        })
    };

    let req = json!({
        "jsonrpc": "2.0",
        "id": 99,
        "method": "tools/call",
        "params": {
            "name": TOOL_TRIGGER_EDGE_DIAGNOSTIC,
            "arguments": {
                "node_id": "agent-01",
                "plugin_name": "icmp-probe",
                "args_json": "{\"target_ip\":\"10.10.0.1\"}"
            }
        }
    });
    let mut line = req.to_string();
    line.push('\n');
    client_io
        .write_all(line.as_bytes())
        .await
        .expect("write req");
    client_io.flush().await.expect("flush req");

    let mut client_reader = BufReader::new(client_io);
    let mut resp_line = String::new();
    tokio::time::timeout(
        Duration::from_secs(5),
        client_reader.read_line(&mut resp_line),
    )
    .await
    .expect("mcp response timeout")
    .expect("read response line");

    let resp: Value = serde_json::from_str(&resp_line).expect("valid JSON-RPC response");
    assert_eq!(resp["id"], 99);
    assert_eq!(resp["result"]["isError"], false);

    let diag_out: DiagnosticToolOutput = serde_json::from_str(
        resp["result"]["content"][0]["text"]
            .as_str()
            .expect("tool content text"),
    )
    .expect("parse DiagnosticToolOutput");

    assert_eq!(diag_out.node_id, "agent-01");
    assert_eq!(diag_out.plugin_name, "icmp-probe");
    assert!(diag_out.success);
    assert_eq!(diag_out.payload["rtt_ms"], 11);
    assert_eq!(diag_out.payload["plugin"], "icmp-probe");
    assert_eq!(server.sessions.pending_diagnostics_count(), 0);

    drop(client_reader);
    drop(agent_tx);
    let _ = stdio_task.await;
    let _ = agent_loop.await;
    server.shutdown().await.expect("server shutdown");
    engine.shutdown().await;
}

#[tokio::test]
async fn trigger_edge_diagnostic_times_out_cleanly_without_leaking_pending_map() {
    let certs = TempCertDir::generate();

    let (server, ingest_rx) = start_server(ServerConfig::new(
        ephemeral_addr(),
        certs.file("ca.crt"),
        certs.file("server.crt"),
        certs.file("server.key"),
    ))
    .await
    .expect("start core-server");
    let server_uri = format!("https://127.0.0.1:{}", server.local_addr.port());

    let engine = spawn_topology_engine(
        ingest_rx,
        Duration::from_millis(200),
        Duration::from_secs(5),
        None,
    )
    .expect("start topology engine");

    // Short 150ms diagnostic timeout to test timeout cleanup deterministically.
    let backend = Arc::new(CoreMcpBackend::new(
        Arc::clone(&engine.topology),
        Arc::clone(&server.sessions),
        Duration::from_millis(150),
    ));
    let mcp_server = McpServer::new(backend);

    // Connect a silent agent ("agent-01") that NEVER replies to DiagnosticCommand.
    let agent_tls = AgentTlsConfig {
        server_name: "localhost".to_owned(),
        ca_cert_path: certs.file("ca.crt"),
        client_cert_path: certs.file("agent-01.crt"),
        client_key_path: certs.file("agent-01.key"),
    };
    let mut client = connect_telemetry_client(&server_uri, &agent_tls)
        .await
        .expect("agent mTLS connect");

    let (agent_tx, agent_rx) = mpsc::channel::<AgentFrame>(16);
    agent_tx
        .send(AgentFrame {
            sequence_id: 1,
            timestamp_unix_ms: 1_700_000_000_000,
            payload: Some(AgentPayload::Hello(AgentHello {
                agent_version: "0.1.0-silent".to_owned(),
                config_sha256: "sha256-test".to_owned(),
                labels: HashMap::new(),
                position: None,
            })),
        })
        .await
        .expect("send AgentHello");

    let response = client
        .connect(ReceiverStream::new(agent_rx))
        .await
        .expect("open stream");
    let mut inbound = response.into_inner();
    let ack = tokio::time::timeout(Duration::from_secs(5), inbound.next())
        .await
        .expect("hello ack timeout")
        .expect("stream item")
        .expect("ack ok");
    assert_eq!(ack.ack_sequence_id, 1);

    let call = json!({
        "jsonrpc": "2.0",
        "id": 100,
        "method": "tools/call",
        "params": {
            "name": TOOL_TRIGGER_EDGE_DIAGNOSTIC,
            "arguments": {
                "node_id": "agent-01",
                "plugin_name": "icmp-probe"
            }
        }
    });

    let raw_resp = mcp_server
        .handle_json_line(&call.to_string())
        .await
        .expect("expected JSON-RPC response");
    let resp: Value = serde_json::from_str(&raw_resp).expect("parse response");

    assert_eq!(resp["id"], 100);
    assert_eq!(resp["result"]["isError"], true);
    let err_text = resp["result"]["content"][0]["text"]
        .as_str()
        .expect("error message text");
    assert!(
        err_text.contains("timed out"),
        "expected clean timeout error, got: {err_text}"
    );

    // Crucial leak check: pending diagnostics map MUST be empty after timeout!
    assert_eq!(
        server.sessions.pending_diagnostics_count(),
        0,
        "pending_diagnostics map leaked an entry after timeout"
    );

    drop(agent_tx);
    drop(inbound);
    server.shutdown().await.expect("server shutdown");
    engine.shutdown().await;
}
