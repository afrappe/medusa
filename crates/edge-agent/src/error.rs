use std::path::PathBuf;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum AgentError {
    #[error("invalid agent configuration: {0}")]
    InvalidConfig(String),

    #[error("failed to read certificate or key file '{path}': {source}")]
    PemRead {
        path: PathBuf,
        #[source]
        source: rustls_pki_types::pem::Error,
    },

    #[error("no certificates found in PEM file '{0}'")]
    EmptyCertFile(PathBuf),

    #[error("invalid TLS server name '{name}': {reason}")]
    InvalidServerName { name: String, reason: String },

    #[error("TLS configuration error: {0}")]
    Tls(#[from] rustls::Error),

    #[error("gRPC transport error: {0}")]
    Transport(#[from] tonic::transport::Error),

    #[error("gRPC status error: {0}")]
    Status(#[from] Box<tonic::Status>),

    #[error("outbound stream channel closed unexpectedly")]
    OutboundChannelClosed,

    #[error(
        "WASM plugin '{plugin_name}' rejected: invalid or missing Ed25519 signature ({reason})"
    )]
    InvalidPluginSignature { plugin_name: String, reason: String },

    #[error("WASM plugin '{plugin_name}' aborted: CPU fuel limit exhausted")]
    PluginFuelExhausted { plugin_name: String },

    #[error("WASM plugin '{plugin_name}' returned error: {message}")]
    PluginExecution {
        plugin_name: String,
        message: String,
    },

    #[error("WASM runtime error for '{plugin_name}': {message}")]
    WasmRuntime {
        plugin_name: String,
        message: String,
    },
}
