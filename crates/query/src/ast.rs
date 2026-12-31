use topology::NodeState;

/// Top-level DSL query AST.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Query {
    FindNodes {
        filter: Option<Expr>,
        limit: Option<usize>,
    },
    FindImpacted {
        node_id: String,
        limit: Option<usize>,
    },
    FindPath {
        from: String,
        to: String,
    },
    FindRootCauses {
        limit: Option<usize>,
    },
}

/// Boolean filter expression inside `WHERE`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Expr {
    Or(Box<Expr>, Box<Expr>),
    And(Box<Expr>, Box<Expr>),
    Not(Box<Expr>),
    Predicate(Predicate),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EqualityOp {
    Eq,
    Ne,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompareOp {
    Eq,
    Ne,
    Gt,
    Ge,
    Lt,
    Le,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Predicate {
    State {
        op: EqualityOp,
        value: NodeState,
    },
    Label {
        key: String,
        op: EqualityOp,
        value: String,
    },
    ImpactCount {
        op: CompareOp,
        value: usize,
    },
    InCycle {
        op: EqualityOp,
        value: bool,
    },
}
