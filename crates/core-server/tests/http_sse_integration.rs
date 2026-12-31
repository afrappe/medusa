use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use core_server::engine::spawn_topology_engine;
use core_server::events::GraphDeltaEvent;
use core_server::http::{
    start_http_server, GraphSnapshotResponse, HttpServerConfig, QueryErrorResponse,
};
use core_server::{start_server, ServerConfig};
use edge_agent::tls::{connect_telemetry_client, AgentTlsConfig};
use proto::agent_frame::Payload as AgentPayload;
use proto::spatial_position::Coords as ProtoCoords;
use proto::{
    AgentFrame, AgentHello, DiscoveredEdge, EdgeType as ProtoEdgeType, GeoPoint,
    NodeState as ProtoNodeState, SpatialPosition as ProtoSpatialPosition, StateDelta,
    TopologyDiscovery,
};
use query::QueryResult;
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;
use topology::NodeState;

static CERT_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempCertDir {
    path: PathBuf,
}

impl TempCertDir {
    fn generate() -> Self {
        let id = CERT_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "medusa-http-sse-test-{}-{}",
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

async fn http_request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: Option<&str>,
) -> (u16, String, String) {
    let mut stream = TcpStream::connect(addr).await.expect("connect HTTP server");
    let body_bytes = body.unwrap_or("").as_bytes();
    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nOrigin: http://localhost:5173\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body_bytes.len(),
        body.unwrap_or("")
    );
    stream
        .write_all(req.as_bytes())
        .await
        .expect("write HTTP req");
    stream.flush().await.expect("flush HTTP req");

    let mut raw = String::new();
    stream
        .read_to_string(&mut raw)
        .await
        .expect("read HTTP response");

    let (head, resp_body) = raw.split_once("\r\n\r\n").expect("HTTP header separator");
    let status_line = head.lines().next().expect("HTTP status line");
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .expect("status code token")
        .parse()
        .expect("numeric status code");

    (status, head.to_owned(), resp_body.to_owned())
}

#[tokio::test]
async fn http_snapshot_query_and_live_sse_state_delta_end_to_end() {
    let certs = TempCertDir::generate();

    let (grpc_server, ingest_rx) = start_server(ServerConfig::new(
        ephemeral_addr(),
        certs.file("ca.crt"),
        certs.file("server.crt"),
        certs.file("server.key"),
    ))
    .await
    .expect("start gRPC server");
    let grpc_uri = format!("https://127.0.0.1:{}", grpc_server.local_addr.port());

    let engine = spawn_topology_engine(
        ingest_rx,
        Duration::from_millis(120),
        Duration::from_secs(10),
        None,
    )
    .expect("start topology engine");

    let http_server = start_http_server(
        HttpServerConfig::new(ephemeral_addr()),
        Arc::clone(&engine.topology),
        engine.events.clone(),
    )
    .await
    .expect("start HTTP/SSE server");
    let http_addr = http_server.local_addr;

    // 1. Open SSE stream `/api/v1/stream/deltas` BEFORE agent sends StateDelta.
    let mut sse_stream = TcpStream::connect(http_addr)
        .await
        .expect("connect SSE endpoint");
    let sse_req = "GET /api/v1/stream/deltas HTTP/1.1\r\nHost: localhost\r\nAccept: text/event-stream\r\n\r\n";
    sse_stream
        .write_all(sse_req.as_bytes())
        .await
        .expect("write SSE request");
    sse_stream.flush().await.expect("flush SSE request");

    let mut sse_reader = BufReader::new(sse_stream);
    let mut header_block = String::new();
    loop {
        let mut line = String::new();
        sse_reader
            .read_line(&mut line)
            .await
            .expect("read SSE header");
        if line == "\r\n" || line == "\n" || line.is_empty() {
            break;
        }
        header_block.push_str(&line);
    }
    assert!(
        header_block.contains("200 OK")
            && header_block
                .to_ascii_lowercase()
                .contains("text/event-stream"),
        "expected 200 text/event-stream, got headers:\n{header_block}"
    );

    // 2. Connect mTLS agent and send AgentHello + TopologyDiscovery + StateDelta(DOWN).
    let agent_tls = AgentTlsConfig {
        server_name: "localhost".to_owned(),
        ca_cert_path: certs.file("ca.crt"),
        client_cert_path: certs.file("agent-01.crt"),
        client_key_path: certs.file("agent-01.key"),
    };
    let mut client = connect_telemetry_client(&grpc_uri, &agent_tls)
        .await
        .expect("agent mTLS connect");
    let (tx, rx) = mpsc::channel::<AgentFrame>(16);

    tx.send(AgentFrame {
        sequence_id: 1,
        timestamp_unix_ms: 1_700_000_000_001,
        payload: Some(AgentPayload::Hello(AgentHello {
            agent_version: "0.1.0".to_owned(),
            config_sha256: "cfg-1".to_owned(),
            labels: HashMap::from([("site".to_owned(), "cdmx".to_owned())]),
            position: Some(ProtoSpatialPosition {
                coords: Some(ProtoCoords::Geo(GeoPoint {
                    latitude: 19.4326,
                    longitude: -99.1332,
                })),
            }),
        })),
    })
    .await
    .expect("send hello");

    tx.send(AgentFrame {
        sequence_id: 2,
        timestamp_unix_ms: 1_700_000_000_002,
        payload: Some(AgentPayload::Discovery(TopologyDiscovery {
            edges: vec![DiscoveredEdge {
                target_node_id: "gw-core-01".to_owned(),
                edge_type: ProtoEdgeType::RoutesThrough as i32,
                ttl_seconds: 120,
                evidence: "icmp:10.10.0.1".to_owned(),
            }],
        })),
    })
    .await
    .expect("send discovery");

    tx.send(AgentFrame {
        sequence_id: 3,
        timestamp_unix_ms: 1_700_000_000_003,
        payload: Some(AgentPayload::StateDelta(StateDelta {
            target_node_id: "gw-core-01".to_owned(),
            component_id: "icmp:reachability".to_owned(),
            previous_state: ProtoNodeState::Ok as i32,
            current_state: ProtoNodeState::Down as i32,
            reason: "3 consecutive timeouts".to_owned(),
            summary_stats: HashMap::from([("loss_pct".to_owned(), 100.0)]),
            position: Some(ProtoSpatialPosition {
                coords: Some(ProtoCoords::Geo(GeoPoint {
                    latitude: 19.44,
                    longitude: -99.14,
                })),
            }),
        })),
    })
    .await
    .expect("send state delta");

    let response = client
        .connect(ReceiverStream::new(rx))
        .await
        .expect("open Connect stream");
    let mut inbound = response.into_inner();
    for expected_seq in 1..=3 {
        let ack = tokio::time::timeout(Duration::from_secs(5), inbound.next())
            .await
            .expect("ack timeout")
            .expect("ack item")
            .expect("ack ok");
        assert_eq!(ack.ack_sequence_id, expected_seq);
    }

    // 3. Read SSE frames until we observe the StateDelta event for gw-core-01.
    let observed_delta = tokio::time::timeout(Duration::from_secs(5), async {
        let mut current_event = String::new();
        loop {
            let mut line = String::new();
            let n = sse_reader
                .read_line(&mut line)
                .await
                .expect("read SSE line");
            assert!(n > 0, "SSE stream closed before StateDelta arrived");
            let trimmed = line.trim();
            if let Some(ev) = trimmed.strip_prefix("event:") {
                current_event = ev.trim().to_owned();
            } else if let Some(data) = trimmed.strip_prefix("data:") {
                if current_event == "state_delta" {
                    let parsed: GraphDeltaEvent =
                        serde_json::from_str(data.trim()).expect("parse GraphDeltaEvent JSON");
                    return parsed;
                }
            }
        }
    })
    .await
    .expect("timed out waiting for SSE state_delta event");

    match observed_delta {
        GraphDeltaEvent::StateDelta {
            node_id,
            current_state,
            summary_stats,
            ..
        } => {
            assert_eq!(node_id, "gw-core-01");
            assert_eq!(current_state, NodeState::Down);
            assert_eq!(summary_stats.get("loss_pct"), Some(&100.0));
        }
        other => panic!("expected StateDelta SSE event, got {other:?}"),
    }

    // 4. Verify `GET /api/v1/topology/snapshot` + CORS header.
    let (snap_status, snap_headers, snap_body) =
        http_request(http_addr, "GET", "/api/v1/topology/snapshot", None).await;
    assert_eq!(snap_status, 200);
    assert!(
        snap_headers
            .to_ascii_lowercase()
            .contains("access-control-allow-origin: http://localhost:5173"),
        "expected CORS header for localhost:5173, got:\n{snap_headers}"
    );
    let snapshot: GraphSnapshotResponse =
        serde_json::from_str(&snap_body).expect("parse GraphSnapshotResponse");
    assert_eq!(snapshot.nodes.len(), 2);
    assert_eq!(snapshot.edges.len(), 1);
    assert_eq!(snapshot.rca.root_causes.len(), 1);
    assert_eq!(snapshot.rca.root_causes[0].node_id, "gw-core-01");

    // 5. Verify `POST /api/v1/query` with valid DSL.
    let valid_body = json!({ "dsl": "FIND nodes WHERE state == \"DOWN\"" }).to_string();
    let (q_status, _, q_body) =
        http_request(http_addr, "POST", "/api/v1/query", Some(&valid_body)).await;
    assert_eq!(q_status, 200);
    let q_res: QueryResult = serde_json::from_str(&q_body).expect("parse QueryResult");
    let QueryResult::Nodes { nodes, .. } = q_res else {
        panic!("expected Nodes query result");
    };
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].node_id, "gw-core-01");

    // 6. Verify `POST /api/v1/query` with invalid DSL returns 400 with line and column.
    let invalid_body = json!({ "dsl": "FIND nodes\nWHERE state == \"BOGUS\"" }).to_string();
    let (bad_status, _, bad_body) =
        http_request(http_addr, "POST", "/api/v1/query", Some(&invalid_body)).await;
    assert_eq!(bad_status, 400);
    let err_res: QueryErrorResponse =
        serde_json::from_str(&bad_body).expect("parse QueryErrorResponse");
    assert_eq!(err_res.line, Some(2));
    assert_eq!(err_res.column, Some(16));

    drop(sse_reader);
    drop(tx);
    drop(inbound);
    http_server.shutdown().await.expect("HTTP server shutdown");
    grpc_server.shutdown().await.expect("gRPC server shutdown");
    engine.shutdown().await;
}
