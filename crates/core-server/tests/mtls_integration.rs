use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use core_server::engine::spawn_topology_engine;
use core_server::{start_server, ServerConfig};
use edge_agent::tls::{connect_telemetry_client, AgentTlsConfig};
use hyper_util::rt::TokioIo;
use proto::agent_frame::Payload as AgentPayload;
use proto::server_frame::Payload as ServerPayload;
use proto::spatial_position::Coords as ProtoCoords;
use proto::telemetry_service_client::TelemetryServiceClient;
use proto::{
    AgentFrame, AgentHello, DiscoveredEdge, EdgeType as ProtoEdgeType, GeoPoint, Heartbeat,
    NodeState as ProtoNodeState, SpatialPosition as ProtoSpatialPosition, StateDelta,
    TopologyDiscovery,
};
use rustls::RootCertStore;
use rustls_pki_types::pem::PemObject;
use rustls_pki_types::{CertificateDer, ServerName};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_rustls::TlsConnector;
use tokio_stream::wrappers::ReceiverStream;
use tokio_stream::StreamExt;
use tonic::transport::{Endpoint, Uri};
use topology::{EdgeType, RcaReport, RootCause, SpatialPosition, Symptom};
use tower::service_fn;

static TEST_DIR_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempCertDir {
    path: PathBuf,
}

impl TempCertDir {
    fn generate() -> Self {
        let id = TEST_DIR_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("medusa-mtls-test-{}-{}", std::process::id(), id));

        let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("failed to resolve repo root");
        let script = repo_root.join("scripts/gen-dev-certs.sh");

        let output = Command::new("bash")
            .arg(&script)
            .arg(&dir)
            .output()
            .expect("failed to execute gen-dev-certs.sh");

        assert!(
            output.status.success(),
            "gen-dev-certs.sh failed: stdout={}, stderr={}",
            String::from_utf8_lossy(&output.stdout),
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

fn ephemeral_bind_addr() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
}

fn load_root_store(ca_path: &Path) -> RootCertStore {
    let mut roots = RootCertStore::empty();
    let iter = CertificateDer::pem_file_iter(ca_path).expect("failed to open ca.crt");
    for cert in iter {
        roots
            .add(cert.expect("failed to parse CA cert"))
            .expect("failed to add CA cert");
    }
    roots
}

#[tokio::test]
async fn rejects_client_without_certificate_over_mtls() {
    let certs = TempCertDir::generate();

    let server_config = ServerConfig::new(
        ephemeral_bind_addr(),
        certs.file("ca.crt"),
        certs.file("server.crt"),
        certs.file("server.key"),
    );

    let (server, _ingest_rx) = start_server(server_config)
        .await
        .expect("server should start on ephemeral port");
    let server_uri = format!("https://127.0.0.1:{}", server.local_addr.port());

    // Build a TLS 1.3 client that trusts the CA but sends NO client certificate.
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let roots = load_root_store(&certs.file("ca.crt"));
    let mut no_auth_tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .expect("TLS 1.3 supported")
        .with_root_certificates(roots)
        .with_no_client_auth();
    no_auth_tls.alpn_protocols = vec![b"h2".to_vec()];

    let connector = TlsConnector::from(Arc::new(no_auth_tls));
    let server_name = ServerName::try_from("localhost".to_owned()).expect("valid DNS name");

    let rpc_attempt = tokio::time::timeout(Duration::from_secs(5), async {
        let channel = Endpoint::from_shared(server_uri)
            .expect("valid URI")
            .connect_with_connector(service_fn(move |uri: Uri| {
                let connector = connector.clone();
                let server_name = server_name.clone();
                async move {
                    let host = uri.host().unwrap_or("127.0.0.1");
                    let port = uri.port_u16().unwrap_or(443);
                    let tcp = TcpStream::connect((host, port)).await?;
                    let tls = connector.connect(server_name, tcp).await?;
                    Ok::<_, io::Error>(TokioIo::new(tls))
                }
            }))
            .await
            .map_err(|e| format!("transport connect failed: {e}"))?;

        let mut client = TelemetryServiceClient::new(channel);
        let (tx, rx) = mpsc::channel::<AgentFrame>(4);
        tx.send(AgentFrame {
            sequence_id: 1,
            timestamp_unix_ms: 1_700_000_000_000,
            payload: Some(AgentPayload::Hello(AgentHello {
                agent_version: "0.1.0".to_owned(),
                config_sha256: "test".to_owned(),
                labels: HashMap::new(),
                position: None,
            })),
        })
        .await
        .map_err(|e| format!("send failed: {e}"))?;

        let response = client
            .connect(ReceiverStream::new(rx))
            .await
            .map_err(|e| format!("rpc connect failed: {e}"))?;
        let mut inbound = response.into_inner();
        match inbound.next().await {
            Some(Ok(frame)) => Ok(frame),
            Some(Err(status)) => Err(format!("stream rejected: {status}")),
            None => Err("stream closed without response".to_owned()),
        }
    })
    .await
    .expect("mTLS rejection check should not time out");

    assert!(
        rpc_attempt.is_err(),
        "connection without client certificate must be rejected by mTLS, but got: {rpc_attempt:?}"
    );

    server.shutdown().await.expect("server shutdown cleanly");
}

#[tokio::test]
async fn valid_agent_completes_mtls_handshake_and_receives_ack() {
    let certs = TempCertDir::generate();

    let server_config = ServerConfig::new(
        ephemeral_bind_addr(),
        certs.file("ca.crt"),
        certs.file("server.crt"),
        certs.file("server.key"),
    );

    let (server, mut ingest_rx) = start_server(server_config)
        .await
        .expect("server should start on ephemeral port");
    let server_uri = format!("https://127.0.0.1:{}", server.local_addr.port());

    let agent_tls = AgentTlsConfig {
        server_name: "localhost".to_owned(),
        ca_cert_path: certs.file("ca.crt"),
        client_cert_path: certs.file("agent-01.crt"),
        client_key_path: certs.file("agent-01.key"),
    };

    let mut client = connect_telemetry_client(&server_uri, &agent_tls)
        .await
        .expect("agent with valid mTLS certificate should connect");

    let (tx, rx) = mpsc::channel::<AgentFrame>(8);
    tx.send(AgentFrame {
        sequence_id: 42,
        timestamp_unix_ms: 1_700_000_000_000,
        payload: Some(AgentPayload::Hello(AgentHello {
            agent_version: "0.1.0-test".to_owned(),
            config_sha256: "sha256-dev".to_owned(),
            labels: HashMap::from([("env".to_owned(), "test".to_owned())]),
            position: None,
        })),
    })
    .await
    .expect("bounded channel send should succeed");

    let response = client
        .connect(ReceiverStream::new(rx))
        .await
        .expect("bidirectional Connect RPC should succeed");
    let mut inbound = response.into_inner();

    let server_frame = tokio::time::timeout(Duration::from_secs(5), inbound.next())
        .await
        .expect("timed out waiting for server ACK")
        .expect("stream yielded None")
        .expect("server returned gRPC error");

    assert_eq!(server_frame.ack_sequence_id, 42);
    assert!(
        server_frame.payload.is_none(),
        "expected clean ACK without backpressure when queue is healthy"
    );

    let ingested = tokio::time::timeout(Duration::from_secs(5), ingest_rx.recv())
        .await
        .expect("timed out waiting for ingested frame")
        .expect("ingest channel closed unexpectedly");

    assert_eq!(ingested.node_id, "agent-01");
    assert_eq!(ingested.frame.sequence_id, 42);

    drop(tx);
    server.shutdown().await.expect("server shutdown cleanly");
}

#[tokio::test]
async fn emits_backpressure_when_bounded_channel_saturates() {
    let certs = TempCertDir::generate();

    let mut server_config = ServerConfig::new(
        ephemeral_bind_addr(),
        certs.file("ca.crt"),
        certs.file("server.crt"),
        certs.file("server.key"),
    );
    server_config.ingest_channel_capacity = 4;
    server_config.backpressure_threshold_pct = 80;

    // Keep _ingest_rx alive without draining to simulate a saturated server pipeline.
    let (server, _ingest_rx) = start_server(server_config)
        .await
        .expect("server should start on ephemeral port");
    let server_uri = format!("https://127.0.0.1:{}", server.local_addr.port());

    let agent_tls = AgentTlsConfig {
        server_name: "localhost".to_owned(),
        ca_cert_path: certs.file("ca.crt"),
        client_cert_path: certs.file("agent-01.crt"),
        client_key_path: certs.file("agent-01.key"),
    };

    let mut client = connect_telemetry_client(&server_uri, &agent_tls)
        .await
        .expect("agent should connect over mTLS");

    let (tx, rx) = mpsc::channel::<AgentFrame>(16);
    for seq in 1..=5 {
        tx.send(AgentFrame {
            sequence_id: seq,
            timestamp_unix_ms: 1_700_000_000_000 + i64::try_from(seq).expect("small seq"),
            payload: Some(AgentPayload::Heartbeat(Heartbeat {
                ring_buffer_usage_pct: 10,
                dropped_low_prio_events: 0,
            })),
        })
        .await
        .expect("send frame");
    }

    let response = client
        .connect(ReceiverStream::new(rx))
        .await
        .expect("Connect RPC should succeed");
    let mut inbound = response.into_inner();

    let mut saw_backpressure = false;
    for seq in 1..=5 {
        let frame = tokio::time::timeout(Duration::from_secs(5), inbound.next())
            .await
            .expect("timed out waiting for server frame")
            .expect("stream ended early")
            .expect("server returned error");

        assert_eq!(frame.ack_sequence_id, seq);
        if let Some(ServerPayload::Backpressure(bp)) = frame.payload {
            if bp.pause_low_priority && bp.server_queue_load_pct >= 80 {
                saw_backpressure = true;
            }
        }
    }

    assert!(
        saw_backpressure,
        "server must emit BackpressureControl with pause_low_priority=true when queue exceeds 80%"
    );

    drop(tx);
    server.shutdown().await.expect("server shutdown cleanly");
}

#[tokio::test]
async fn topology_engine_processes_hello_discovery_state_delta_and_rca() {
    let certs = TempCertDir::generate();

    let server_config = ServerConfig::new(
        ephemeral_bind_addr(),
        certs.file("ca.crt"),
        certs.file("server.crt"),
        certs.file("server.key"),
    );

    let (server, ingest_rx) = start_server(server_config)
        .await
        .expect("server should start on ephemeral port");
    let server_uri = format!("https://127.0.0.1:{}", server.local_addr.port());

    let (rca_tx, mut rca_rx) = mpsc::channel::<RcaReport>(8);
    let engine = spawn_topology_engine(
        ingest_rx,
        Duration::from_millis(150),
        Duration::from_millis(200),
        Some(rca_tx),
    )
    .expect("topology engine should start");

    let agent_tls = AgentTlsConfig {
        server_name: "localhost".to_owned(),
        ca_cert_path: certs.file("ca.crt"),
        client_cert_path: certs.file("agent-01.crt"),
        client_key_path: certs.file("agent-01.key"),
    };

    let mut client = connect_telemetry_client(&server_uri, &agent_tls)
        .await
        .expect("agent should connect over mTLS");

    let (tx, rx) = mpsc::channel::<AgentFrame>(16);

    // 1. AgentHello with SpatialPosition
    tx.send(AgentFrame {
        sequence_id: 1,
        timestamp_unix_ms: 1_700_000_000_001,
        payload: Some(AgentPayload::Hello(AgentHello {
            agent_version: "0.1.0".to_owned(),
            config_sha256: "cfg-hash".to_owned(),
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

    // 2. TopologyDiscovery: agent-01 HardDepends on db-primary with TTL 60s
    tx.send(AgentFrame {
        sequence_id: 2,
        timestamp_unix_ms: 1_700_000_000_002,
        payload: Some(AgentPayload::Discovery(TopologyDiscovery {
            edges: vec![DiscoveredEdge {
                target_node_id: "db-primary".to_owned(),
                edge_type: ProtoEdgeType::HardDepends as i32,
                ttl_seconds: 60,
                evidence: "tcp:5432 activo".to_owned(),
            }],
        })),
    })
    .await
    .expect("send discovery");

    // 3. StateDelta: child (agent-01) reports Down BEFORE parent (db-primary)
    tx.send(AgentFrame {
        sequence_id: 3,
        timestamp_unix_ms: 1_700_000_000_003,
        payload: Some(AgentPayload::StateDelta(StateDelta {
            target_node_id: String::new(),
            component_id: "service:api".to_owned(),
            previous_state: ProtoNodeState::Ok as i32,
            current_state: ProtoNodeState::Down as i32,
            reason: "connection refused".to_owned(),
            summary_stats: HashMap::new(),
            position: None,
        })),
    })
    .await
    .expect("send agent down");

    // 4. StateDelta: remote probed parent (db-primary) reports Down within debounce window
    tx.send(AgentFrame {
        sequence_id: 4,
        timestamp_unix_ms: 1_700_000_000_050,
        payload: Some(AgentPayload::StateDelta(StateDelta {
            target_node_id: "db-primary".to_owned(),
            component_id: "icmp:reachability".to_owned(),
            previous_state: ProtoNodeState::Ok as i32,
            current_state: ProtoNodeState::Down as i32,
            reason: "100% packet loss".to_owned(),
            summary_stats: HashMap::from([("loss_pct".to_owned(), 100.0)]),
            position: None,
        })),
    })
    .await
    .expect("send db down");

    let response = client
        .connect(ReceiverStream::new(rx))
        .await
        .expect("Connect RPC should succeed");
    let mut inbound = response.into_inner();

    for expected_seq in 1..=4 {
        let frame = tokio::time::timeout(Duration::from_secs(5), inbound.next())
            .await
            .expect("timed out waiting for ACK")
            .expect("stream ended")
            .expect("server error");
        assert_eq!(frame.ack_sequence_id, expected_seq);
    }

    let report = tokio::time::timeout(Duration::from_secs(5), rca_rx.recv())
        .await
        .expect("timed out waiting for debounced RCA report")
        .expect("RCA channel closed");

    assert_eq!(
        report.root_causes,
        vec![RootCause {
            node_id: "db-primary".to_owned(),
            impacted_nodes: vec!["agent-01".to_owned()],
        }]
    );
    assert_eq!(
        report.symptoms,
        vec![Symptom {
            node_id: "agent-01".to_owned(),
            root_cause_id: "db-primary".to_owned(),
        }]
    );

    {
        let state = engine.topology.read().await;
        let agent = state
            .graph
            .get_node("agent-01")
            .expect("agent-01 registered");
        assert_eq!(
            agent.position,
            Some(SpatialPosition::Geo {
                latitude: 19.4326,
                longitude: -99.1332,
            })
        );
        assert!(state
            .graph
            .has_edge("agent-01", "db-primary", &EdgeType::HardDepends));
    }

    drop(tx);
    server.shutdown().await.expect("server shutdown cleanly");
    engine.shutdown().await;
}
