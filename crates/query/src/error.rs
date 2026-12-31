use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum QueryError {
    #[error("lexer error at line {line}, column {column}: {message}")]
    Lex {
        message: String,
        line: usize,
        column: usize,
    },

    #[error("syntax error at line {line}, column {column}: {message}")]
    Syntax {
        message: String,
        line: usize,
        column: usize,
    },

    #[error("query exceeds maximum recursion depth ({max_depth}) at line {line}, column {column}")]
    MaxRecursionDepth {
        max_depth: usize,
        line: usize,
        column: usize,
    },

    #[error("node '{0}' not found in topology")]
    NodeNotFound(String),
}
