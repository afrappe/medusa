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
}
