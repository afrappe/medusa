use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum TopologyError {
    #[error("node_id must not be empty")]
    EmptyNodeId,

    #[error("self-dependency edge is not allowed for node '{node_id}'")]
    SelfLoop { node_id: String },

    #[error("RedundantGroup edge requires a non-empty group_id")]
    EmptyGroupId,

    #[error("debounce correlation window must be greater than zero")]
    ZeroDebounceWindow,
}
