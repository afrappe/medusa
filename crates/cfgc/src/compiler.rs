use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::CfgcError;
use crate::schema::{
    AgentPluginRule, ClusterConfig, EdgeTypeSpec, IcmpProbeConfig, IcmpTargetSpec, NodeSpec,
    PluginConfigSpec, SpatialPositionSpec, StaticEdgeSpec, SUPPORTED_SCHEMA_VERSION,
};

pub const ARTIFACT_MAGIC: [u8; 4] = *b"MDSA";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputFormat {
    Yaml,
    Json,
    Auto,
}

/// Binary-serializable (bincode-compatible, externally tagged) representation of `ClusterConfig`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompiledClusterConfig {
    pub version: u32,
    pub nodes: Vec<CompiledNode>,
    pub edges: Vec<CompiledEdge>,
    pub plugins: Vec<CompiledPluginRule>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompiledNode {
    pub node_id: String,
    pub labels: BTreeMap<String, String>,
    pub position: Option<CompiledPosition>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum CompiledPosition {
    Geo { latitude: f64, longitude: f64 },
    Canvas { layer_id: String, x: f64, y: f64 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompiledEdge {
    pub from: String,
    pub to: String,
    pub edge_type: EdgeTypeSpec,
    pub group_id: Option<String>,
    pub evidence: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompiledPluginRule {
    pub agent_node_id: String,
    pub plugin_name: String,
    pub enabled: bool,
    pub config: CompiledPluginConfig,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum CompiledPluginConfig {
    IcmpProbe(IcmpProbeConfig),
    RawJson { payload: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompiledArtifact {
    pub magic: [u8; 4],
    pub format_version: u32,
    pub config: CompiledClusterConfig,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompiledOutput {
    pub bytes: Vec<u8>,
    pub sha256_hex: String,
    pub node_count: usize,
    pub edge_count: usize,
    pub plugin_count: usize,
}

impl From<ClusterConfig> for CompiledClusterConfig {
    fn from(value: ClusterConfig) -> Self {
        Self {
            version: value.version,
            nodes: value.nodes.into_iter().map(CompiledNode::from).collect(),
            edges: value.edges.into_iter().map(CompiledEdge::from).collect(),
            plugins: value
                .plugins
                .into_iter()
                .map(CompiledPluginRule::from)
                .collect(),
        }
    }
}

impl From<NodeSpec> for CompiledNode {
    fn from(value: NodeSpec) -> Self {
        Self {
            node_id: value.node_id,
            labels: value.labels,
            position: value.position.map(CompiledPosition::from),
        }
    }
}

impl From<SpatialPositionSpec> for CompiledPosition {
    fn from(value: SpatialPositionSpec) -> Self {
        match value {
            SpatialPositionSpec::Geo {
                latitude,
                longitude,
            } => Self::Geo {
                latitude,
                longitude,
            },
            SpatialPositionSpec::Canvas { layer_id, x, y } => Self::Canvas { layer_id, x, y },
        }
    }
}

impl From<StaticEdgeSpec> for CompiledEdge {
    fn from(value: StaticEdgeSpec) -> Self {
        Self {
            from: value.from,
            to: value.to,
            edge_type: value.edge_type,
            group_id: value.group_id,
            evidence: value.evidence,
        }
    }
}

impl From<AgentPluginRule> for CompiledPluginRule {
    fn from(value: AgentPluginRule) -> Self {
        Self {
            agent_node_id: value.agent_node_id,
            plugin_name: value.plugin_name,
            enabled: value.enabled,
            config: match value.config {
                PluginConfigSpec::IcmpProbe(cfg) => CompiledPluginConfig::IcmpProbe(cfg),
                PluginConfigSpec::RawJson { payload } => CompiledPluginConfig::RawJson { payload },
            },
        }
    }
}

impl From<CompiledClusterConfig> for ClusterConfig {
    fn from(value: CompiledClusterConfig) -> Self {
        Self {
            version: value.version,
            nodes: value
                .nodes
                .into_iter()
                .map(|n| NodeSpec {
                    node_id: n.node_id,
                    labels: n.labels,
                    position: n.position.map(|p| match p {
                        CompiledPosition::Geo {
                            latitude,
                            longitude,
                        } => SpatialPositionSpec::Geo {
                            latitude,
                            longitude,
                        },
                        CompiledPosition::Canvas { layer_id, x, y } => {
                            SpatialPositionSpec::Canvas { layer_id, x, y }
                        }
                    }),
                })
                .collect(),
            edges: value
                .edges
                .into_iter()
                .map(|e| StaticEdgeSpec {
                    from: e.from,
                    to: e.to,
                    edge_type: e.edge_type,
                    group_id: e.group_id,
                    evidence: e.evidence,
                })
                .collect(),
            plugins: value
                .plugins
                .into_iter()
                .map(|p| AgentPluginRule {
                    agent_node_id: p.agent_node_id,
                    plugin_name: p.plugin_name,
                    enabled: p.enabled,
                    config: match p.config {
                        CompiledPluginConfig::IcmpProbe(IcmpProbeConfig {
                            window_seconds,
                            targets,
                        }) => PluginConfigSpec::IcmpProbe(IcmpProbeConfig {
                            window_seconds,
                            targets: targets.into_iter().map(|t: IcmpTargetSpec| t).collect(),
                        }),
                        CompiledPluginConfig::RawJson { payload } => {
                            PluginConfigSpec::RawJson { payload }
                        }
                    },
                })
                .collect(),
        }
    }
}

/// Parses, validates, canonicalizes, and compiles YAML/JSON into an immutable binary artifact
/// with a deterministic SHA-256 digest.
pub fn compile_str(raw: &str, format: InputFormat) -> Result<CompiledOutput, CfgcError> {
    let parsed: ClusterConfig = match format {
        InputFormat::Json => serde_json::from_str(raw)?,
        InputFormat::Yaml => serde_yaml_ng::from_str(raw)?,
        InputFormat::Auto => {
            if raw.trim_start().starts_with('{') {
                serde_json::from_str(raw)?
            } else {
                serde_yaml_ng::from_str(raw)?
            }
        }
    };

    parsed.validate()?;
    let canonical = parsed.canonicalized();

    let artifact = CompiledArtifact {
        magic: ARTIFACT_MAGIC,
        format_version: SUPPORTED_SCHEMA_VERSION,
        config: CompiledClusterConfig::from(canonical),
    };

    let bytes = bincode::serde::encode_to_vec(&artifact, bincode::config::standard())?;
    let sha256_hex = sha256_hex(&bytes);

    Ok(CompiledOutput {
        node_count: artifact.config.nodes.len(),
        edge_count: artifact.config.edges.len(),
        plugin_count: artifact.config.plugins.len(),
        bytes,
        sha256_hex,
    })
}

/// Decodes and validates an immutable binary artifact produced by [`compile_str`].
pub fn decode_artifact(bytes: &[u8]) -> Result<CompiledArtifact, CfgcError> {
    let (artifact, _): (CompiledArtifact, usize) =
        bincode::serde::decode_from_slice(bytes, bincode::config::standard())?;

    if artifact.magic != ARTIFACT_MAGIC || artifact.format_version != SUPPORTED_SCHEMA_VERSION {
        return Err(CfgcError::InvalidArtifactHeader);
    }

    ClusterConfig::from(artifact.config.clone()).validate()?;
    Ok(artifact)
}

/// Compiles an input YAML/JSON file on disk and writes the immutable binary + `.sha256` sidecar.
pub fn compile_file(input: &Path, output: &Path) -> Result<CompiledOutput, CfgcError> {
    let raw = fs::read_to_string(input).map_err(|source| CfgcError::Io {
        path: input.to_path_buf(),
        source,
    })?;

    let format = match input
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("json") => InputFormat::Json,
        Some("yaml" | "yml") => InputFormat::Yaml,
        _ => InputFormat::Auto,
    };

    let compiled = compile_str(&raw, format)?;

    if let Some(parent) = output.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|source| CfgcError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
    }

    fs::write(output, &compiled.bytes).map_err(|source| CfgcError::Io {
        path: output.to_path_buf(),
        source,
    })?;

    let sha_path = output.with_extension("sha256");
    fs::write(&sha_path, format!("{}\n", compiled.sha256_hex)).map_err(|source| CfgcError::Io {
        path: sha_path,
        source,
    })?;

    Ok(compiled)
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}
