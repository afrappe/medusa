use std::path::PathBuf;

use thiserror::Error;

#[derive(Debug, Error)]
pub enum CfgcError {
    #[error("I/O error on '{path}': {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("YAML parse error: {0}")]
    YamlParse(#[from] serde_yaml_ng::Error),

    #[error("JSON parse error: {0}")]
    JsonParse(#[from] serde_json::Error),

    #[error("schema validation failed: {0}")]
    Validation(String),

    #[error("binary serialization failed: {0}")]
    Encode(#[from] bincode::error::EncodeError),

    #[error("binary deserialization failed: {0}")]
    Decode(#[from] bincode::error::DecodeError),

    #[error("invalid compiled artifact header or format version")]
    InvalidArtifactHeader,

    #[error("invalid Ed25519 key material: {0}")]
    InvalidKey(String),

    #[error("invalid Ed25519 signature: {0}")]
    InvalidSignature(String),
}
