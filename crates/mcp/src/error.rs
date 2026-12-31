use thiserror::Error;

#[derive(Debug, Error)]
pub enum McpError {
    #[error("invalid parameters: {0}")]
    InvalidParams(String),

    #[error("resource not found: {0}")]
    ResourceNotFound(String),

    #[error("tool not found: {0}")]
    ToolNotFound(String),

    #[error("query execution failed: {0}")]
    Query(#[from] query::QueryError),

    #[error("diagnostic failed: {0}")]
    DiagnosticFailed(String),

    #[error("diagnostic timed out: {0}")]
    DiagnosticTimeout(String),

    #[error("internal server error: {0}")]
    Internal(String),

    #[error("transport I/O error: {0}")]
    Io(#[from] std::io::Error),
}
