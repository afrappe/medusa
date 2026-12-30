use std::collections::{BTreeMap, HashSet};
use std::net::IpAddr;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::error::CfgcError;

pub const SUPPORTED_SCHEMA_VERSION: u32 = 1;

/// Declarative cluster & edge-plugin configuration parsed from YAML or JSON.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClusterConfig {
    pub version: u32,
    pub nodes: Vec<NodeSpec>,
    #[serde(default)]
    pub edges: Vec<StaticEdgeSpec>,
    #[serde(default)]
    pub plugins: Vec<AgentPluginRule>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeSpec {
    pub node_id: String,
    #[serde(default)]
    pub labels: BTreeMap<String, String>,
    #[serde(default)]
    pub position: Option<SpatialPositionSpec>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SpatialPositionSpec {
    Geo { latitude: f64, longitude: f64 },
    Canvas { layer_id: String, x: f64, y: f64 },
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeTypeSpec {
    HardDepends,
    SoftDepends,
    RedundantGroup,
    RoutesThrough,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StaticEdgeSpec {
    pub from: String,
    pub to: String,
    #[serde(rename = "type")]
    pub edge_type: EdgeTypeSpec,
    #[serde(default)]
    pub group_id: Option<String>,
    #[serde(default)]
    pub evidence: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentPluginRule {
    pub agent_node_id: String,
    pub plugin_name: String,
    #[serde(default = "default_enabled")]
    pub enabled: bool,
    pub config: PluginConfigSpec,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PluginConfigSpec {
    IcmpProbe(IcmpProbeConfig),
    RawJson { payload: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IcmpProbeConfig {
    #[serde(default = "default_window_seconds")]
    pub window_seconds: u32,
    pub targets: Vec<IcmpTargetSpec>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IcmpTargetSpec {
    pub target_node_id: String,
    pub ip: String,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u32,
    pub degraded_rtt_ms: u32,
    #[serde(default = "default_degraded_loss_pct")]
    pub degraded_loss_pct: f64,
    pub down_after_failures: u32,
    #[serde(default = "default_edge_ttl_seconds")]
    pub edge_ttl_seconds: u32,
}

fn default_enabled() -> bool {
    true
}

fn default_window_seconds() -> u32 {
    300
}

fn default_timeout_ms() -> u32 {
    1_000
}

fn default_degraded_loss_pct() -> f64 {
    20.0
}

fn default_edge_ttl_seconds() -> u32 {
    120
}

impl ClusterConfig {
    /// Performs strict schema and static topology consistency validation.
    pub fn validate(&self) -> Result<(), CfgcError> {
        if self.version != SUPPORTED_SCHEMA_VERSION {
            return Err(CfgcError::Validation(format!(
                "unsupported schema version {}, expected {SUPPORTED_SCHEMA_VERSION}",
                self.version
            )));
        }

        if self.nodes.is_empty() {
            return Err(CfgcError::Validation(
                "at least one node must be declared".to_owned(),
            ));
        }

        let mut declared_nodes: HashSet<&str> = HashSet::with_capacity(self.nodes.len());
        for node in &self.nodes {
            let trimmed = node.node_id.trim();
            if trimmed.is_empty() {
                return Err(CfgcError::Validation(
                    "node_id must not be empty".to_owned(),
                ));
            }
            if !declared_nodes.insert(trimmed) {
                return Err(CfgcError::Validation(format!(
                    "duplicate node_id '{trimmed}'"
                )));
            }
            if let Some(pos) = &node.position {
                validate_position(trimmed, pos)?;
            }
        }

        for edge in &self.edges {
            if !declared_nodes.contains(edge.from.as_str()) {
                return Err(CfgcError::Validation(format!(
                    "edge references undeclared source node '{}'",
                    edge.from
                )));
            }
            if !declared_nodes.contains(edge.to.as_str()) {
                return Err(CfgcError::Validation(format!(
                    "edge references undeclared target node '{}'",
                    edge.to
                )));
            }
            if edge.from == edge.to {
                return Err(CfgcError::Validation(format!(
                    "self-loop edge is not allowed on node '{}'",
                    edge.from
                )));
            }
            if edge.edge_type == EdgeTypeSpec::RedundantGroup {
                let valid = edge
                    .group_id
                    .as_deref()
                    .is_some_and(|g| !g.trim().is_empty());
                if !valid {
                    return Err(CfgcError::Validation(format!(
                        "redundant_group edge from '{}' to '{}' requires non-empty group_id",
                        edge.from, edge.to
                    )));
                }
            }
        }

        for rule in &self.plugins {
            if !declared_nodes.contains(rule.agent_node_id.as_str()) {
                return Err(CfgcError::Validation(format!(
                    "plugin rule '{}' references undeclared agent_node_id '{}'",
                    rule.plugin_name, rule.agent_node_id
                )));
            }
            if rule.plugin_name.trim().is_empty() {
                return Err(CfgcError::Validation(
                    "plugin_name must not be empty".to_owned(),
                ));
            }

            match &rule.config {
                PluginConfigSpec::IcmpProbe(icmp) => {
                    validate_icmp_probe(icmp, &declared_nodes)?;
                }
                PluginConfigSpec::RawJson { payload } => {
                    let _: serde_json::Value = serde_json::from_str(payload).map_err(|err| {
                        CfgcError::Validation(format!(
                            "plugin '{}' raw_json payload is invalid JSON: {err}",
                            rule.plugin_name
                        ))
                    })?;
                }
            }
        }

        Ok(())
    }

    /// Produces a canonically sorted copy so binary serialization and SHA-256 are deterministic.
    pub fn canonicalized(&self) -> Self {
        let mut copy = self.clone();
        copy.nodes.sort_by(|a, b| a.node_id.cmp(&b.node_id));
        copy.edges.sort_by(|a, b| {
            (&a.from, &a.to, &a.edge_type, &a.group_id, &a.evidence).cmp(&(
                &b.from,
                &b.to,
                &b.edge_type,
                &b.group_id,
                &b.evidence,
            ))
        });
        copy.plugins.sort_by(|a, b| {
            (&a.agent_node_id, &a.plugin_name).cmp(&(&b.agent_node_id, &b.plugin_name))
        });
        for rule in &mut copy.plugins {
            if let PluginConfigSpec::IcmpProbe(icmp) = &mut rule.config {
                icmp.targets
                    .sort_by(|a, b| a.target_node_id.cmp(&b.target_node_id));
            }
        }
        copy
    }
}

fn validate_position(node_id: &str, pos: &SpatialPositionSpec) -> Result<(), CfgcError> {
    match pos {
        SpatialPositionSpec::Geo {
            latitude,
            longitude,
        } => {
            if !latitude.is_finite() || !(-90.0..=90.0).contains(latitude) {
                return Err(CfgcError::Validation(format!(
                    "node '{node_id}' has out-of-range latitude {latitude}"
                )));
            }
            if !longitude.is_finite() || !(-180.0..=180.0).contains(longitude) {
                return Err(CfgcError::Validation(format!(
                    "node '{node_id}' has out-of-range longitude {longitude}"
                )));
            }
        }
        SpatialPositionSpec::Canvas { layer_id, x, y } => {
            if layer_id.trim().is_empty() {
                return Err(CfgcError::Validation(format!(
                    "node '{node_id}' canvas position requires non-empty layer_id"
                )));
            }
            if !x.is_finite() || !y.is_finite() {
                return Err(CfgcError::Validation(format!(
                    "node '{node_id}' canvas position coordinates must be finite"
                )));
            }
        }
    }
    Ok(())
}

fn validate_icmp_probe(
    icmp: &IcmpProbeConfig,
    declared_nodes: &HashSet<&str>,
) -> Result<(), CfgcError> {
    if icmp.window_seconds == 0 {
        return Err(CfgcError::Validation(
            "icmp_probe.window_seconds must be greater than zero".to_owned(),
        ));
    }
    if icmp.targets.is_empty() {
        return Err(CfgcError::Validation(
            "icmp_probe.targets must contain at least one target".to_owned(),
        ));
    }

    let mut seen_targets: HashSet<&str> = HashSet::with_capacity(icmp.targets.len());
    for target in &icmp.targets {
        if !declared_nodes.contains(target.target_node_id.as_str()) {
            return Err(CfgcError::Validation(format!(
                "icmp_probe target '{}' is not declared in nodes",
                target.target_node_id
            )));
        }
        if !seen_targets.insert(target.target_node_id.as_str()) {
            return Err(CfgcError::Validation(format!(
                "duplicate icmp_probe target '{}'",
                target.target_node_id
            )));
        }
        if IpAddr::from_str(&target.ip).is_err() {
            return Err(CfgcError::Validation(format!(
                "icmp_probe target '{}' has invalid IP address '{}'",
                target.target_node_id, target.ip
            )));
        }
        if target.timeout_ms == 0 {
            return Err(CfgcError::Validation(format!(
                "icmp_probe target '{}' timeout_ms must be > 0",
                target.target_node_id
            )));
        }
        if target.degraded_rtt_ms == 0 {
            return Err(CfgcError::Validation(format!(
                "icmp_probe target '{}' degraded_rtt_ms must be > 0",
                target.target_node_id
            )));
        }
        if !target.degraded_loss_pct.is_finite()
            || !(0.0..=100.0).contains(&target.degraded_loss_pct)
        {
            return Err(CfgcError::Validation(format!(
                "icmp_probe target '{}' degraded_loss_pct must be between 0.0 and 100.0",
                target.target_node_id
            )));
        }
        if target.down_after_failures == 0 {
            return Err(CfgcError::Validation(format!(
                "icmp_probe target '{}' down_after_failures must be > 0",
                target.target_node_id
            )));
        }
        if target.edge_ttl_seconds == 0 {
            return Err(CfgcError::Validation(format!(
                "icmp_probe target '{}' edge_ttl_seconds must be > 0",
                target.target_node_id
            )));
        }
    }

    Ok(())
}
