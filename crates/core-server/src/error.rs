use std::path::PathBuf;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum ServerError {
    #[error("invalid server configuration: {0}")]
    InvalidConfig(String),

    #[error("failed to read certificate or key file '{path}': {source}")]
    PemRead {
        path: PathBuf,
        #[source]
        source: rustls_pki_types::pem::Error,
    },

    #[error("no certificates found in PEM file '{0}'")]
    EmptyCertFile(PathBuf),

    #[error("failed to add CA certificate to root store: {0}")]
    RootStore(#[from] rustls::Error),

    #[error("failed to build mTLS client verifier: {0}")]
    ClientVerifier(#[from] rustls::server::VerifierBuilderError),

    #[error("client certificate missing from verified mTLS session")]
    MissingClientCert,

    #[error("failed to parse client X.509 certificate: {0}")]
    InvalidClientCert(String),

    #[error("client X.509 certificate does not contain a valid SAN (DNS or URI) for node_id")]
    MissingClientSan,

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("gRPC transport error: {0}")]
    Transport(#[from] tonic::transport::Error),

    #[error("topology engine error: {0}")]
    Topology(#[from] topology::TopologyError),

    #[error("agent '{0}' is not currently connected")]
    AgentNotConnected(String),

    #[error("agent '{0}' command channel is saturated or closed")]
    AgentCommandDeliveryFailed(String),

    #[error("diagnostic '{request_id}' on agent '{node_id}' timed out after {timeout_ms}ms")]
    DiagnosticTimeout {
        node_id: String,
        request_id: String,
        timeout_ms: u64,
    },

    #[error("diagnostic '{request_id}' on agent '{node_id}' cancelled (agent disconnected)")]
    DiagnosticCancelled { node_id: String, request_id: String },

    #[error("MCP server error: {0}")]
    Mcp(#[from] mcp::McpError),
}
