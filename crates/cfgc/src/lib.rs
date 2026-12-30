#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::print_stdout,
        clippy::print_stderr
    )
)]

pub mod compiler;
pub mod crypto;
pub mod error;
pub mod schema;

pub use compiler::{
    compile_file, compile_str, decode_artifact, sha256_hex, CompiledArtifact, CompiledOutput,
    InputFormat, ARTIFACT_MAGIC,
};
pub use crypto::{
    generate_keypair, load_signing_key, load_verifying_key, sign_bytes, sign_wasm_file,
    verify_bytes, write_keypair,
};
pub use error::CfgcError;
pub use schema::{
    AgentPluginRule, ClusterConfig, EdgeTypeSpec, IcmpProbeConfig, IcmpTargetSpec, NodeSpec,
    PluginConfigSpec, SpatialPositionSpec, StaticEdgeSpec, SUPPORTED_SCHEMA_VERSION,
};

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn compiles_vantage_point_yaml_with_deterministic_sha256() {
        let example_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../examples/vantage-point.yaml")
            .canonicalize()
            .expect("examples/vantage-point.yaml should exist");

        let raw = std::fs::read_to_string(&example_path).expect("read vantage-point.yaml");
        let first = compile_str(&raw, InputFormat::Yaml).expect("first compilation succeeds");
        let second = compile_str(&raw, InputFormat::Yaml).expect("second compilation succeeds");

        assert_eq!(first.bytes, second.bytes);
        assert_eq!(first.sha256_hex, second.sha256_hex);
        assert_eq!(first.sha256_hex.len(), 64);
        assert_eq!(first.node_count, 4);
        assert_eq!(first.plugin_count, 1);

        let decoded = decode_artifact(&first.bytes).expect("artifact roundtrips cleanly");
        assert_eq!(decoded.magic, ARTIFACT_MAGIC);
        assert_eq!(decoded.config.nodes.len(), 4);
    }

    #[test]
    fn rejects_invalid_yaml_schema_and_dangling_references() {
        // 1. Unknown field rejected by deny_unknown_fields.
        let unknown_field = r#"
version: 1
nodes:
  - node_id: agent-01
    unexpected_key: 123
"#;
        assert!(compile_str(unknown_field, InputFormat::Yaml).is_err());

        // 2. Dangling edge target rejected by static consistency validation.
        let dangling_edge = r#"
version: 1
nodes:
  - node_id: agent-01
edges:
  - from: agent-01
    to: ghost-router
    type: routes_through
    evidence: "static"
"#;
        let err = compile_str(dangling_edge, InputFormat::Yaml).expect_err("must reject dangling");
        assert!(matches!(err, CfgcError::Validation(_)));

        // 3. Invalid IP address in icmp_probe rejected.
        let invalid_ip = r#"
version: 1
nodes:
  - node_id: agent-01
  - node_id: gw-01
plugins:
  - agent_node_id: agent-01
    plugin_name: icmp-probe
    config:
      kind: icmp_probe
      window_seconds: 300
      targets:
        - target_node_id: gw-01
          ip: "999.999.999.999"
          timeout_ms: 1000
          degraded_rtt_ms: 100
          down_after_failures: 3
"#;
        let err = compile_str(invalid_ip, InputFormat::Yaml).expect_err("must reject invalid IP");
        assert!(matches!(err, CfgcError::Validation(_)));
    }
}
