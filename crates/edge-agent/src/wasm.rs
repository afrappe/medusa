use std::collections::HashMap;
use std::net::IpAddr;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ed25519_dalek::{Signature, VerifyingKey};
use tracing::{debug, error, info, trace, warn};
use wasmtime::component::{Component, HasSelf, Linker, ResourceTable};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder, Trap};
use wasmtime_wasi::{WasiCtx, WasiCtxBuilder, WasiCtxView, WasiView};

use crate::error::AgentError;
use crate::icmp::IcmpProber;
use crate::ring_buffer::RingBuffer;

wasmtime::component::bindgen!({
    path: "../../plugins/wit/edge-plugin.wit",
    world: "edge-plugin",
});

pub use observability::edge::types::{
    DiscoveredEdge as WitDiscoveredEdge, EdgeType as WitEdgeType, NodeState as WitNodeState,
    PluginOutput as WitPluginOutput, StatKv as WitStatKv, StateDelta as WitStateDelta,
};

pub const DEFAULT_FUEL_PER_CALL: u64 = 5_000_000;
pub const DEFAULT_MAX_MEMORY_BYTES: usize = 16 * 1024 * 1024; // 16 MiB
pub const DEFAULT_MAX_TABLE_ELEMENTS: usize = 10_000;
pub const DEFAULT_MAX_INSTANCES: usize = 10;

/// Strict sandbox quotas enforced on every instantiated WASM plugin.
#[derive(Clone, Copy, Debug)]
pub struct WasmSandboxConfig {
    pub fuel_per_call: u64,
    pub max_memory_bytes: usize,
    pub max_table_elements: usize,
    pub max_instances: usize,
}

impl Default for WasmSandboxConfig {
    fn default() -> Self {
        Self {
            fuel_per_call: DEFAULT_FUEL_PER_CALL,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
            max_table_elements: DEFAULT_MAX_TABLE_ELEMENTS,
            max_instances: DEFAULT_MAX_INSTANCES,
        }
    }
}

/// Strictly verifies a detached 64-byte Ed25519 signature over `wasm_bytes` BEFORE Wasmtime
/// touches the untrusted buffer.
pub fn verify_wasm_signature(
    plugin_name: &str,
    wasm_bytes: &[u8],
    signature_bytes: &[u8],
    verifying_key: &VerifyingKey,
) -> Result<(), AgentError> {
    let sig_array: [u8; 64] =
        signature_bytes
            .try_into()
            .map_err(|_| AgentError::InvalidPluginSignature {
                plugin_name: plugin_name.to_owned(),
                reason: format!(
                    "expected 64-byte Ed25519 signature, got {} bytes",
                    signature_bytes.len()
                ),
            })?;
    let signature = Signature::from_bytes(&sig_array);
    verifying_key
        .verify_strict(wasm_bytes, &signature)
        .map_err(|err| AgentError::InvalidPluginSignature {
            plugin_name: plugin_name.to_owned(),
            reason: err.to_string(),
        })
}

struct PluginHostState {
    plugin_name: String,
    wasi: WasiCtx,
    table: ResourceTable,
    limits: StoreLimits,
    ring_buffer: Arc<Mutex<RingBuffer>>,
    icmp_prober: Arc<dyn IcmpProber>,
}

impl WasiView for PluginHostState {
    fn ctx(&mut self) -> WasiCtxView<'_> {
        WasiCtxView {
            ctx: &mut self.wasi,
            table: &mut self.table,
        }
    }
}

impl observability::edge::types::Host for PluginHostState {}

impl observability::edge::host::Host for PluginHostState {
    fn log(&mut self, level: String, message: String) {
        match level.to_ascii_lowercase().as_str() {
            "error" => error!(plugin = %self.plugin_name, "{message}"),
            "warn" | "warning" => warn!(plugin = %self.plugin_name, "{message}"),
            "debug" => debug!(plugin = %self.plugin_name, "{message}"),
            "trace" => trace!(plugin = %self.plugin_name, "{message}"),
            _ => info!(plugin = %self.plugin_name, "{message}"),
        }
    }

    fn get_window_samples(&mut self, metric_key: String, last_seconds: u32) -> Vec<f64> {
        match self.ring_buffer.lock() {
            Ok(mut rb) => rb.get_window_samples(&metric_key, last_seconds, Instant::now()),
            Err(_) => {
                warn!(
                    plugin = %self.plugin_name,
                    metric_key = %metric_key,
                    "ring buffer mutex poisoned during get_window_samples"
                );
                Vec::new()
            }
        }
    }

    fn push_sample(&mut self, metric_key: String, value: f64) {
        match self.ring_buffer.lock() {
            Ok(mut rb) => rb.push_sample(&metric_key, value, Instant::now()),
            Err(_) => {
                warn!(
                    plugin = %self.plugin_name,
                    metric_key = %metric_key,
                    "ring buffer mutex poisoned during push_sample"
                );
            }
        }
    }

    fn icmp_ping(&mut self, target_ip: String, timeout_ms: u32) -> Result<u32, String> {
        let ip = IpAddr::from_str(&target_ip)
            .map_err(|err| format!("invalid target IP '{target_ip}': {err}"))?;
        let timeout = std::time::Duration::from_millis(u64::from(timeout_ms.max(1)));
        self.icmp_prober.ping(ip, timeout)
    }
}

/// Shared Wasmtime Component Model runtime configured with mandatory Ed25519 verification,
/// fuel metering, and strict linear memory limits.
pub struct WasmPluginRuntime {
    engine: Engine,
    verifying_key: VerifyingKey,
    sandbox: WasmSandboxConfig,
}

impl WasmPluginRuntime {
    pub fn new(
        verifying_key: VerifyingKey,
        sandbox: WasmSandboxConfig,
    ) -> Result<Self, AgentError> {
        let mut config = Config::new();
        config.wasm_component_model(true);
        config.consume_fuel(true);

        let engine = Engine::new(&config).map_err(|err| AgentError::WasmRuntime {
            plugin_name: "<engine>".to_owned(),
            message: err.to_string(),
        })?;

        Ok(Self {
            engine,
            verifying_key,
            sandbox,
        })
    }

    /// Verifies the Ed25519 signature over `wasm_bytes` and, only if valid, compiles and
    /// instantiates the Component Model plugin inside a fuel- and memory-limited sandbox.
    pub fn load_plugin(
        &self,
        plugin_name: impl Into<String>,
        wasm_bytes: &[u8],
        signature_bytes: &[u8],
        ring_buffer: Arc<Mutex<RingBuffer>>,
        icmp_prober: Arc<dyn IcmpProber>,
    ) -> Result<LoadedPlugin, AgentError> {
        let plugin_name = plugin_name.into();

        // Mandatory cryptographic check BEFORE Wasmtime sees any untrusted bytes.
        verify_wasm_signature(
            &plugin_name,
            wasm_bytes,
            signature_bytes,
            &self.verifying_key,
        )?;

        let component =
            Component::new(&self.engine, wasm_bytes).map_err(|err| AgentError::WasmRuntime {
                plugin_name: plugin_name.clone(),
                message: format!("failed to compile WASM component: {err}"),
            })?;

        let mut linker = Linker::<PluginHostState>::new(&self.engine);
        wasmtime_wasi::p2::add_to_linker_sync(&mut linker).map_err(|err| {
            AgentError::WasmRuntime {
                plugin_name: plugin_name.clone(),
                message: format!("failed to link WASI p2: {err}"),
            }
        })?;
        EdgePlugin::add_to_linker::<_, HasSelf<_>>(&mut linker, |state: &mut PluginHostState| {
            state
        })
        .map_err(|err| AgentError::WasmRuntime {
            plugin_name: plugin_name.clone(),
            message: format!("failed to link edge-plugin host interface: {err}"),
        })?;

        let limits = StoreLimitsBuilder::new()
            .memory_size(self.sandbox.max_memory_bytes)
            .table_elements(self.sandbox.max_table_elements)
            .instances(self.sandbox.max_instances)
            .build();

        // Zero-capability WASI context: no preopened dirs, no inherited env, no sockets.
        let wasi = WasiCtxBuilder::new().build();

        let host_state = PluginHostState {
            plugin_name: plugin_name.clone(),
            wasi,
            table: ResourceTable::new(),
            limits,
            ring_buffer,
            icmp_prober,
        };

        let mut store = Store::new(&self.engine, host_state);
        store.limiter(|state| &mut state.limits);
        store
            .set_fuel(self.sandbox.fuel_per_call)
            .map_err(|err| AgentError::WasmRuntime {
                plugin_name: plugin_name.clone(),
                message: format!("failed to configure fuel: {err}"),
            })?;

        let bindings = EdgePlugin::instantiate(&mut store, &component, &linker)
            .map_err(|err| classify_wasm_error(&plugin_name, err))?;

        info!(
            plugin = %plugin_name,
            fuel_per_call = self.sandbox.fuel_per_call,
            max_memory_bytes = self.sandbox.max_memory_bytes,
            "verified Ed25519 signature and instantiated sandboxed WASM plugin"
        );

        Ok(LoadedPlugin {
            plugin_name,
            store,
            bindings,
            fuel_per_call: self.sandbox.fuel_per_call,
        })
    }
}

/// An instantiated, sandboxed `world edge-plugin` component ready for lifecycle calls.
pub struct LoadedPlugin {
    plugin_name: String,
    store: Store<PluginHostState>,
    bindings: EdgePlugin,
    fuel_per_call: u64,
}

impl LoadedPlugin {
    pub fn init(&mut self, config_bytes: &[u8]) -> Result<(), AgentError> {
        self.refuel()?;
        let res = self
            .bindings
            .call_init(&mut self.store, config_bytes)
            .map_err(|err| classify_wasm_error(&self.plugin_name, err))?;
        res.map_err(|message| AgentError::PluginExecution {
            plugin_name: self.plugin_name.clone(),
            message,
        })
    }

    pub fn evaluate(&mut self) -> Result<WitPluginOutput, AgentError> {
        self.refuel()?;
        let res = self
            .bindings
            .call_evaluate(&mut self.store)
            .map_err(|err| classify_wasm_error(&self.plugin_name, err))?;
        res.map_err(|message| AgentError::PluginExecution {
            plugin_name: self.plugin_name.clone(),
            message,
        })
    }

    pub fn run_diagnostic(&mut self, args_json: &str) -> Result<String, AgentError> {
        self.refuel()?;
        let res = self
            .bindings
            .call_run_diagnostic(&mut self.store, args_json)
            .map_err(|err| classify_wasm_error(&self.plugin_name, err))?;
        res.map_err(|message| AgentError::PluginExecution {
            plugin_name: self.plugin_name.clone(),
            message,
        })
    }

    fn refuel(&mut self) -> Result<(), AgentError> {
        self.store
            .set_fuel(self.fuel_per_call)
            .map_err(|err| AgentError::WasmRuntime {
                plugin_name: self.plugin_name.clone(),
                message: format!("failed to replenish fuel: {err}"),
            })
    }
}

/// Converts a WIT `StateDelta` emitted by a WASM plugin into the gRPC `proto::StateDelta`.
pub fn wit_delta_to_proto(delta: &WitStateDelta, previous: proto::NodeState) -> proto::StateDelta {
    let summary_stats: HashMap<String, f64> = delta
        .summary_stats
        .iter()
        .map(|kv| (kv.key.clone(), kv.value))
        .collect();

    let current_state = match delta.current_state {
        WitNodeState::Ok => proto::NodeState::Ok,
        WitNodeState::Degraded => proto::NodeState::Degraded,
        WitNodeState::Down => proto::NodeState::Down,
    };

    proto::StateDelta {
        target_node_id: delta.target_node_id.clone().unwrap_or_default(),
        component_id: delta.component_id.clone(),
        previous_state: previous as i32,
        current_state: current_state as i32,
        reason: delta.reason.clone(),
        summary_stats,
        position: None,
    }
}

/// Converts a WIT `DiscoveredEdge` emitted by a WASM plugin into the gRPC `proto::DiscoveredEdge`.
pub fn wit_edge_to_proto(edge: &WitDiscoveredEdge) -> proto::DiscoveredEdge {
    let edge_type = match edge.edge_type {
        WitEdgeType::HardDepends => proto::EdgeType::HardDepends,
        WitEdgeType::SoftDepends => proto::EdgeType::SoftDepends,
        WitEdgeType::RedundantGroup => proto::EdgeType::RedundantGroup,
        WitEdgeType::RoutesThrough => proto::EdgeType::RoutesThrough,
    };

    proto::DiscoveredEdge {
        target_node_id: edge.target_node_id.clone(),
        edge_type: edge_type as i32,
        ttl_seconds: edge.ttl_seconds,
        evidence: edge.evidence.clone(),
    }
}

fn classify_wasm_error(plugin_name: &str, err: wasmtime::Error) -> AgentError {
    if let Some(Trap::OutOfFuel) = err.downcast_ref::<Trap>() {
        warn!(plugin = %plugin_name, "WASM plugin trapped with OutOfFuel");
        return AgentError::PluginFuelExhausted {
            plugin_name: plugin_name.to_owned(),
        };
    }

    AgentError::WasmRuntime {
        plugin_name: plugin_name.to_owned(),
        message: err.to_string(),
    }
}
