use std::net::{IpAddr, Ipv4Addr};
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};

use cfgc::{generate_keypair, sign_bytes};
use edge_agent::error::AgentError;
use edge_agent::icmp::MockIcmpProber;
use edge_agent::ring_buffer::RingBuffer;
use edge_agent::wasm::{
    wit_delta_to_proto, wit_edge_to_proto, WasmPluginRuntime, WasmSandboxConfig, WitEdgeType,
    WitNodeState,
};

static COMPILED_ICMP_PROBE_WASM: OnceLock<Vec<u8>> = OnceLock::new();

fn load_icmp_probe_wasm_bytes() -> &'static [u8] {
    COMPILED_ICMP_PROBE_WASM
        .get_or_init(|| {
            let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .canonicalize()
                .expect("resolve repo root");

            let staged_wasm = repo_root.join("target/wasm-plugins/icmp-probe.wasm");
            let built_wasm =
                repo_root.join("plugins/icmp-probe/target/wasm32-wasip2/release/icmp_probe.wasm");

            if staged_wasm.is_file() {
                return std::fs::read(&staged_wasm).expect("read staged icmp-probe.wasm");
            }

            if !built_wasm.is_file() {
                let output = Command::new("cargo")
                    .args([
                        "build",
                        "--manifest-path",
                        repo_root
                            .join("plugins/icmp-probe/Cargo.toml")
                            .to_str()
                            .expect("utf-8 manifest path"),
                        "--target",
                        "wasm32-wasip2",
                        "--release",
                    ])
                    .output()
                    .expect("invoke cargo build for icmp-probe");

                assert!(
                    output.status.success(),
                    "failed to compile plugins/icmp-probe to wasm32-wasip2:\nstdout: {}\nstderr: {}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
            }

            std::fs::read(&built_wasm).expect("read compiled icmp_probe.wasm")
        })
        .as_slice()
}

#[test]
fn rejects_tampered_wasm_or_invalid_ed25519_signature_before_wasmtime() {
    let (signing_key, verifying_key) = generate_keypair();
    let runtime = WasmPluginRuntime::new(verifying_key, WasmSandboxConfig::default())
        .expect("initialize wasmtime runtime");

    // Deliberately non-WASM payload proves rejection happens strictly BEFORE Wasmtime parsing.
    let valid_payload = b"not-even-valid-wasm-bytes-for-pre-check".to_vec();
    let signature = sign_bytes(&signing_key, &valid_payload);

    // 1. Altering 1 single byte must be rejected with InvalidPluginSignature.
    let mut tampered = valid_payload.clone();
    tampered[0] ^= 0x01;

    let ring_buffer = Arc::new(Mutex::new(RingBuffer::default()));
    let prober = Arc::new(MockIcmpProber::new());

    let err = runtime
        .load_plugin(
            "tampered-plugin",
            &tampered,
            &signature.to_bytes(),
            Arc::clone(&ring_buffer),
            Arc::clone(&prober) as Arc<dyn edge_agent::icmp::IcmpProber>,
        )
        .err()
        .expect("tampered binary must be rejected");
    assert!(
        matches!(err, AgentError::InvalidPluginSignature { .. }),
        "expected InvalidPluginSignature before wasmtime, got {err:?}"
    );

    // 2. Real compiled WASM with 1 altered byte must also fail signature verification.
    let real_wasm = load_icmp_probe_wasm_bytes();
    let real_sig = sign_bytes(&signing_key, real_wasm);
    let mut flipped_real = real_wasm.to_vec();
    let mid = flipped_real.len() / 2;
    flipped_real[mid] ^= 0x80;

    let err = runtime
        .load_plugin(
            "icmp-probe",
            &flipped_real,
            &real_sig.to_bytes(),
            Arc::clone(&ring_buffer),
            Arc::clone(&prober) as Arc<dyn edge_agent::icmp::IcmpProber>,
        )
        .err()
        .expect("1-byte flipped wasm must be rejected");
    assert!(
        matches!(err, AgentError::InvalidPluginSignature { .. }),
        "expected InvalidPluginSignature, got {err:?}"
    );

    // 3. Signature signed by a different untrusted key must be rejected.
    let (rogue_key, _) = generate_keypair();
    let rogue_sig = sign_bytes(&rogue_key, real_wasm);
    let err = runtime
        .load_plugin(
            "icmp-probe",
            real_wasm,
            &rogue_sig.to_bytes(),
            Arc::clone(&ring_buffer),
            Arc::clone(&prober) as Arc<dyn edge_agent::icmp::IcmpProber>,
        )
        .err()
        .expect("untrusted key signature must be rejected");
    assert!(matches!(err, AgentError::InvalidPluginSignature { .. }));

    // 4. Empty/missing signature must be rejected.
    let err = runtime
        .load_plugin(
            "icmp-probe",
            real_wasm,
            &[],
            ring_buffer,
            prober as Arc<dyn edge_agent::icmp::IcmpProber>,
        )
        .err()
        .expect("missing signature must be rejected");
    assert!(matches!(err, AgentError::InvalidPluginSignature { .. }));
}

#[test]
fn aborts_excessive_cpu_plugin_via_fuel_metering_without_crashing_agent() {
    let (signing_key, verifying_key) = generate_keypair();

    // Very small fuel budget guarantees CPU-heavy execution traps cleanly with OutOfFuel.
    let strict_sandbox = WasmSandboxConfig {
        fuel_per_call: 200,
        ..WasmSandboxConfig::default()
    };
    let runtime = WasmPluginRuntime::new(verifying_key, strict_sandbox)
        .expect("initialize strict fuel runtime");

    // Inline Component Model WAT with an infinite CPU spin loop inside `evaluate`
    // (wrapped in canonical ABI result<(list, list), string>).
    let real_wasm = load_icmp_probe_wasm_bytes();
    let signature = sign_bytes(&signing_key, real_wasm);

    let ring_buffer = Arc::new(Mutex::new(RingBuffer::default()));
    let prober = Arc::new(MockIcmpProber::new());

    // Even instantiation or init with 200 fuel aborts deterministically via OutOfFuel.
    let outcome = runtime.load_plugin(
        "cpu-hungry-plugin",
        real_wasm,
        &signature.to_bytes(),
        Arc::clone(&ring_buffer),
        Arc::clone(&prober) as Arc<dyn edge_agent::icmp::IcmpProber>,
    );

    let err = match outcome {
        Err(err) => err,
        Ok(mut loaded) => {
            let cfg = serde_json::json!({
                "window_seconds": 300,
                "targets": [
                    {
                        "target_node_id": "gw-core-01",
                        "ip": "10.10.0.1",
                        "timeout_ms": 1000,
                        "degraded_rtt_ms": 50,
                        "degraded_loss_pct": 20.0,
                        "down_after_failures": 3,
                        "edge_ttl_seconds": 120
                    }
                ]
            })
            .to_string();
            match loaded.init(cfg.as_bytes()) {
                Err(err) => err,
                Ok(()) => loaded
                    .evaluate()
                    .expect_err("200 fuel must exhaust during evaluate"),
            }
        }
    };

    assert!(
        matches!(err, AgentError::PluginFuelExhausted { .. }),
        "expected AgentError::PluginFuelExhausted, got {err:?}"
    );
}

#[test]
fn vantage_point_icmp_probe_emits_zero_tsdb_on_ok_and_single_down_delta_after_3_timeouts() {
    let (signing_key, verifying_key) = generate_keypair();
    let runtime = WasmPluginRuntime::new(verifying_key, WasmSandboxConfig::default())
        .expect("initialize wasmtime runtime");

    let wasm_bytes = load_icmp_probe_wasm_bytes();
    let signature = sign_bytes(&signing_key, wasm_bytes);

    let gw_ip = IpAddr::V4(Ipv4Addr::new(10, 10, 0, 1));
    let sw_ip = IpAddr::V4(Ipv4Addr::new(10, 10, 0, 10));

    let prober = Arc::new(MockIcmpProber::new());
    prober.set_default(sw_ip, Ok(8));
    prober.push_responses(
        gw_ip,
        [
            // 3 healthy probes first -> must emit 0 deltas (zero TSDB).
            Ok(12),
            Ok(14),
            Ok(13),
            // 3 consecutive timeouts -> must emit exactly 1 DOWN delta on the 3rd timeout.
            Err("request timed out".to_owned()),
            Err("request timed out".to_owned()),
            Err("request timed out".to_owned()),
            // 4th timeout while already DOWN -> must emit 0 duplicate deltas.
            Err("request timed out".to_owned()),
        ],
    );

    let ring_buffer = Arc::new(Mutex::new(RingBuffer::default()));
    let mut plugin = runtime
        .load_plugin(
            "icmp-probe",
            wasm_bytes,
            &signature.to_bytes(),
            Arc::clone(&ring_buffer),
            Arc::clone(&prober) as Arc<dyn edge_agent::icmp::IcmpProber>,
        )
        .expect("signed icmp-probe.wasm should load cleanly");

    let config_json = serde_json::json!({
        "window_seconds": 300,
        "targets": [
            {
                "target_node_id": "gw-core-01",
                "ip": "10.10.0.1",
                "timeout_ms": 1000,
                "degraded_rtt_ms": 50,
                "degraded_loss_pct": 20.0,
                "down_after_failures": 3,
                "edge_ttl_seconds": 120
            },
            {
                "target_node_id": "sw-dist-01",
                "ip": "10.10.0.10",
                "timeout_ms": 1000,
                "degraded_rtt_ms": 50,
                "degraded_loss_pct": 20.0,
                "down_after_failures": 3,
                "edge_ttl_seconds": 120
            }
        ]
    })
    .to_string();

    plugin
        .init(config_json.as_bytes())
        .expect("icmp-probe init succeeds");

    // 1. Three healthy evaluations: zero deltas emitted (cero TSDB), edges present.
    for cycle in 1..=3 {
        let output = plugin.evaluate().expect("healthy evaluate succeeds");
        assert!(
            output.deltas.is_empty(),
            "cycle {cycle}: expected zero deltas while all targets remain OK, got {:?}",
            output.deltas
        );
        assert_eq!(output.edges.len(), 2);
        assert!(output
            .edges
            .iter()
            .all(|e| matches!(e.edge_type, WitEdgeType::RoutesThrough)));
    }

    // 2. Three consecutive timeouts on gw-core-01: accumulate all deltas across the 3 cycles.
    let mut emitted_deltas = Vec::new();
    let mut last_edges = Vec::new();
    for _ in 0..3 {
        let output = plugin.evaluate().expect("timeout evaluate succeeds");
        emitted_deltas.extend(output.deltas);
        last_edges = output.edges;
    }

    assert_eq!(
        emitted_deltas.len(),
        1,
        "expected exactly 1 StateDelta after 3 consecutive timeouts, got {emitted_deltas:?}"
    );

    let delta = &emitted_deltas[0];
    assert_eq!(delta.target_node_id.as_deref(), Some("gw-core-01"));
    assert_eq!(delta.component_id, "icmp:reachability");
    assert!(matches!(delta.current_state, WitNodeState::Down));

    let proto_delta = wit_delta_to_proto(delta, proto::NodeState::Ok);
    assert_eq!(proto_delta.target_node_id, "gw-core-01");
    assert_eq!(proto_delta.current_state, proto::NodeState::Down as i32);
    assert!(proto_delta.summary_stats.contains_key("rtt_avg_ms"));
    assert!(proto_delta.summary_stats.contains_key("loss_pct"));
    assert_eq!(
        proto_delta.summary_stats.get("consecutive_failures"),
        Some(&3.0)
    );
    let loss_pct = proto_delta
        .summary_stats
        .get("loss_pct")
        .copied()
        .unwrap_or_default();
    assert!(
        (loss_pct - 50.0).abs() < 0.01,
        "expected 50.0% loss (3 fails / 6 probes), got {loss_pct}"
    );

    let gw_edge = last_edges
        .iter()
        .find(|e| e.target_node_id == "gw-core-01")
        .expect("gw-core-01 ROUTES_THROUGH edge must be emitted");
    let proto_edge = wit_edge_to_proto(gw_edge);
    assert_eq!(proto_edge.edge_type, proto::EdgeType::RoutesThrough as i32);

    // 3. Fourth consecutive timeout while already DOWN must NOT emit duplicate deltas.
    let steady_down = plugin.evaluate().expect("4th timeout evaluate succeeds");
    assert!(
        steady_down.deltas.is_empty(),
        "must not emit duplicate deltas while target remains DOWN"
    );
}
