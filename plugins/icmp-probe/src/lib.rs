#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stdout,
    clippy::print_stderr
)]

use std::sync::Mutex;

use serde::{Deserialize, Serialize};

wit_bindgen::generate!({
    path: "../wit/edge-plugin.wit",
    world: "edge-plugin",
});

use observability::edge::host;
use observability::edge::types::{DiscoveredEdge, EdgeType, NodeState, StatKv, StateDelta};

#[derive(Debug, Deserialize)]
struct PluginConfig {
    #[serde(default = "default_window_seconds")]
    window_seconds: u32,
    targets: Vec<TargetConfig>,
}

#[derive(Debug, Deserialize)]
struct TargetConfig {
    target_node_id: String,
    ip: String,
    #[serde(default = "default_timeout_ms")]
    timeout_ms: u32,
    degraded_rtt_ms: u32,
    #[serde(default = "default_degraded_loss_pct")]
    degraded_loss_pct: f64,
    down_after_failures: u32,
    #[serde(default = "default_edge_ttl_seconds")]
    edge_ttl_seconds: u32,
}

#[derive(Debug)]
struct TargetState {
    config: TargetConfig,
    last_state: NodeState,
    consecutive_failures: u32,
}

#[derive(Debug)]
struct PluginState {
    window_seconds: u32,
    targets: Vec<TargetState>,
}

#[derive(Debug, Deserialize)]
struct DiagnosticRequest {
    target_ip: Option<String>,
    timeout_ms: Option<u32>,
}

#[derive(Debug, Serialize)]
struct DiagnosticProbeEntry {
    target_node_id: String,
    ip: String,
    ok: bool,
    rtt_ms: Option<u32>,
    error: Option<String>,
}

static STATE: Mutex<Option<PluginState>> = Mutex::new(None);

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

struct IcmpProbePlugin;

impl Guest for IcmpProbePlugin {
    fn init(config_bytes: Vec<u8>) -> Result<(), String> {
        let parsed: PluginConfig = serde_json::from_slice(&config_bytes)
            .map_err(|err| format!("failed to parse icmp-probe config JSON: {err}"))?;

        if parsed.window_seconds == 0 {
            return Err("window_seconds must be greater than zero".to_owned());
        }
        if parsed.targets.is_empty() {
            return Err("at least one ICMP target must be configured".to_owned());
        }

        let mut targets = Vec::with_capacity(parsed.targets.len());
        for target in parsed.targets {
            if target.target_node_id.trim().is_empty() {
                return Err("target_node_id must not be empty".to_owned());
            }
            if target.ip.trim().is_empty() {
                return Err(format!(
                    "target '{}' must specify a non-empty IP address",
                    target.target_node_id
                ));
            }
            if target.timeout_ms == 0 || target.down_after_failures == 0 {
                return Err(format!(
                    "target '{}' requires timeout_ms > 0 and down_after_failures > 0",
                    target.target_node_id
                ));
            }
            targets.push(TargetState {
                config: target,
                last_state: NodeState::Ok,
                consecutive_failures: 0,
            });
        }

        let target_count = targets.len();
        let mut guard = STATE
            .lock()
            .map_err(|_| "icmp-probe state lock poisoned".to_owned())?;
        *guard = Some(PluginState {
            window_seconds: parsed.window_seconds,
            targets,
        });

        host::log(
            "info",
            &format!(
                "icmp-probe initialized with {target_count} targets (window={}s)",
                parsed.window_seconds
            ),
        );
        Ok(())
    }

    fn evaluate() -> Result<PluginOutput, String> {
        let mut guard = STATE
            .lock()
            .map_err(|_| "icmp-probe state lock poisoned".to_owned())?;
        let state = guard
            .as_mut()
            .ok_or_else(|| "icmp-probe has not been initialized".to_owned())?;

        let window_seconds = state.window_seconds;
        let mut deltas = Vec::new();
        let mut edges = Vec::with_capacity(state.targets.len());

        for target in &mut state.targets {
            let ok_key = format!("icmp:{}:ok", target.config.target_node_id);
            let rtt_key = format!("icmp:{}:rtt_ms", target.config.target_node_id);

            let ping_result = host::icmp_ping(&target.config.ip, target.config.timeout_ms);
            let succeeded = match &ping_result {
                Ok(rtt_ms) => {
                    target.consecutive_failures = 0;
                    host::push_sample(&ok_key, 1.0);
                    host::push_sample(&rtt_key, f64::from(*rtt_ms));
                    true
                }
                Err(err) => {
                    target.consecutive_failures = target.consecutive_failures.saturating_add(1);
                    host::push_sample(&ok_key, 0.0);
                    host::log(
                        "warn",
                        &format!(
                            "icmp probe failed for {} ({}): {err} (consecutive={})",
                            target.config.target_node_id,
                            target.config.ip,
                            target.consecutive_failures
                        ),
                    );
                    false
                }
            };

            let ok_samples = host::get_window_samples(&ok_key, window_seconds);
            let rtt_samples = host::get_window_samples(&rtt_key, window_seconds);

            let loss_pct = compute_loss_pct(&ok_samples);
            let rtt_avg_ms = compute_mean(&rtt_samples);

            let (new_state, reason) = evaluate_target_state(
                target.last_state,
                succeeded,
                target.consecutive_failures,
                loss_pct,
                rtt_avg_ms,
                &target.config,
            );

            // Zero-TSDB rule: emit a StateDelta ONLY on state transitions.
            if new_state != target.last_state {
                target.last_state = new_state;
                deltas.push(StateDelta {
                    target_node_id: Some(target.config.target_node_id.clone()),
                    component_id: "icmp:reachability".to_owned(),
                    current_state: new_state,
                    reason,
                    summary_stats: vec![
                        StatKv {
                            key: "rtt_avg_ms".to_owned(),
                            value: rtt_avg_ms,
                        },
                        StatKv {
                            key: "loss_pct".to_owned(),
                            value: loss_pct,
                        },
                        StatKv {
                            key: "consecutive_failures".to_owned(),
                            value: f64::from(target.consecutive_failures),
                        },
                    ],
                });
            }

            edges.push(DiscoveredEdge {
                target_node_id: target.config.target_node_id.clone(),
                edge_type: EdgeType::RoutesThrough,
                ttl_seconds: target.config.edge_ttl_seconds,
                evidence: format!("icmp:{} vantage-point", target.config.ip),
            });
        }

        Ok(PluginOutput { deltas, edges })
    }

    fn run_diagnostic(args_json: String) -> Result<String, String> {
        let req: DiagnosticRequest = if args_json.trim().is_empty() {
            DiagnosticRequest {
                target_ip: None,
                timeout_ms: None,
            }
        } else {
            serde_json::from_str(&args_json)
                .map_err(|err| format!("invalid diagnostic args JSON: {err}"))?
        };

        let mut results = Vec::new();
        if let Some(ip) = req.target_ip {
            let timeout_ms = req.timeout_ms.unwrap_or_else(default_timeout_ms);
            match host::icmp_ping(&ip, timeout_ms) {
                Ok(rtt) => results.push(DiagnosticProbeEntry {
                    target_node_id: ip.clone(),
                    ip,
                    ok: true,
                    rtt_ms: Some(rtt),
                    error: None,
                }),
                Err(err) => results.push(DiagnosticProbeEntry {
                    target_node_id: ip.clone(),
                    ip,
                    ok: false,
                    rtt_ms: None,
                    error: Some(err),
                }),
            }
        } else {
            let guard = STATE
                .lock()
                .map_err(|_| "icmp-probe state lock poisoned".to_owned())?;
            let state = guard
                .as_ref()
                .ok_or_else(|| "icmp-probe has not been initialized".to_owned())?;

            for target in &state.targets {
                let timeout_ms = req.timeout_ms.unwrap_or(target.config.timeout_ms);
                match host::icmp_ping(&target.config.ip, timeout_ms) {
                    Ok(rtt) => results.push(DiagnosticProbeEntry {
                        target_node_id: target.config.target_node_id.clone(),
                        ip: target.config.ip.clone(),
                        ok: true,
                        rtt_ms: Some(rtt),
                        error: None,
                    }),
                    Err(err) => results.push(DiagnosticProbeEntry {
                        target_node_id: target.config.target_node_id.clone(),
                        ip: target.config.ip.clone(),
                        ok: false,
                        rtt_ms: None,
                        error: Some(err),
                    }),
                }
            }
        }

        serde_json::to_string(&results)
            .map_err(|err| format!("failed to serialize diagnostic result: {err}"))
    }
}

fn compute_loss_pct(ok_samples: &[f64]) -> f64 {
    if ok_samples.is_empty() {
        return 0.0;
    }
    let failures = ok_samples.iter().filter(|&&v| v < 0.5).count();
    (failures as f64 / ok_samples.len() as f64) * 100.0
}

fn compute_mean(samples: &[f64]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples.iter().copied().sum();
    sum / samples.len() as f64
}

fn evaluate_target_state(
    last_state: NodeState,
    succeeded: bool,
    consecutive_failures: u32,
    loss_pct: f64,
    rtt_avg_ms: f64,
    cfg: &TargetConfig,
) -> (NodeState, String) {
    if consecutive_failures >= cfg.down_after_failures {
        return (
            NodeState::Down,
            format!("{consecutive_failures} consecutive ICMP timeouts (loss_pct={loss_pct:.1}%)"),
        );
    }

    if !succeeded {
        return (last_state, String::new());
    }

    if rtt_avg_ms >= f64::from(cfg.degraded_rtt_ms) || loss_pct >= cfg.degraded_loss_pct {
        return (
            NodeState::Degraded,
            format!("degraded reachability (rtt_avg_ms={rtt_avg_ms:.1}, loss_pct={loss_pct:.1}%)"),
        );
    }

    (
        NodeState::Ok,
        format!("recovered reachability (rtt_avg_ms={rtt_avg_ms:.1}, loss_pct={loss_pct:.1}%)"),
    )
}

export!(IcmpProbePlugin);
