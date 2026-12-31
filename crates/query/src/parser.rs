use topology::NodeState;

use crate::ast::{CompareOp, EqualityOp, Expr, Predicate, Query};
use crate::error::QueryError;
use crate::lexer::{tokenize, Span, Token, TokenKind};

pub const DEFAULT_MAX_RECURSION_DEPTH: usize = 32;

/// Parses a DSL query string into a strongly typed [`Query`] AST using a bounded recursive-descent
/// parser that reports exact line and column errors.
pub fn parse_query(input: &str, max_recursion_depth: usize) -> Result<Query, QueryError> {
    let tokens = tokenize(input)?;
    let mut parser = Parser {
        tokens,
        pos: 0,
        max_recursion_depth: max_recursion_depth.max(1),
    };
    let query = parser.parse_query()?;
    parser.expect_eof()?;
    Ok(query)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    max_recursion_depth: usize,
}

impl Parser {
    fn peek(&self) -> &Token {
        self.tokens.get(self.pos).unwrap_or_else(|| {
            // `tokenize` always appends a terminating Eof token; fall back safely if empty.
            static FALLBACK_EOF: Token = Token {
                kind: TokenKind::Eof,
                span: Span { line: 1, column: 1 },
            };
            self.tokens.last().unwrap_or(&FALLBACK_EOF)
        })
    }

    fn advance(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn peek_keyword(&self, expected: &str) -> bool {
        matches!(&self.peek().kind, TokenKind::Ident(s) if s.eq_ignore_ascii_case(expected))
    }

    fn expect_keyword(&mut self, expected: &str) -> Result<Span, QueryError> {
        let tok = self.peek().clone();
        if matches!(&tok.kind, TokenKind::Ident(s) if s.eq_ignore_ascii_case(expected)) {
            self.advance();
            Ok(tok.span)
        } else {
            Err(QueryError::Syntax {
                message: format!("expected keyword '{expected}', found {:?}", tok.kind),
                line: tok.span.line,
                column: tok.span.column,
            })
        }
    }

    fn expect_string(&mut self) -> Result<(String, Span), QueryError> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::StringLit(val) => {
                self.advance();
                Ok((val, tok.span))
            }
            other => Err(QueryError::Syntax {
                message: format!("expected string literal, found {other:?}"),
                line: tok.span.line,
                column: tok.span.column,
            }),
        }
    }

    fn expect_usize(&mut self) -> Result<(usize, Span), QueryError> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Number(n) => {
                self.advance();
                let converted = usize::try_from(n).map_err(|_| QueryError::Syntax {
                    message: format!("number '{n}' exceeds platform usize"),
                    line: tok.span.line,
                    column: tok.span.column,
                })?;
                Ok((converted, tok.span))
            }
            other => Err(QueryError::Syntax {
                message: format!("expected non-negative integer, found {other:?}"),
                line: tok.span.line,
                column: tok.span.column,
            }),
        }
    }

    fn expect_eof(&self) -> Result<(), QueryError> {
        let tok = self.peek();
        if tok.kind == TokenKind::Eof {
            Ok(())
        } else {
            Err(QueryError::Syntax {
                message: format!("unexpected trailing token {:?}", tok.kind),
                line: tok.span.line,
                column: tok.span.column,
            })
        }
    }

    fn parse_query(&mut self) -> Result<Query, QueryError> {
        self.expect_keyword("FIND")?;

        let target = self.peek().clone();
        match &target.kind {
            TokenKind::Ident(word) if word.eq_ignore_ascii_case("nodes") => {
                self.advance();
                let filter = if self.peek_keyword("WHERE") {
                    self.advance();
                    Some(self.parse_or(0)?)
                } else {
                    None
                };
                let limit = self.parse_optional_limit()?;
                Ok(Query::FindNodes { filter, limit })
            }
            TokenKind::Ident(word) if word.eq_ignore_ascii_case("impacted") => {
                self.advance();
                self.expect_keyword("BY")?;
                let (node_id, _) = self.expect_string()?;
                let limit = self.parse_optional_limit()?;
                Ok(Query::FindImpacted { node_id, limit })
            }
            TokenKind::Ident(word) if word.eq_ignore_ascii_case("path") => {
                self.advance();
                self.expect_keyword("FROM")?;
                let (from, _) = self.expect_string()?;
                self.expect_keyword("TO")?;
                let (to, _) = self.expect_string()?;
                Ok(Query::FindPath { from, to })
            }
            TokenKind::Ident(word) if word.eq_ignore_ascii_case("root_causes") => {
                self.advance();
                let limit = self.parse_optional_limit()?;
                Ok(Query::FindRootCauses { limit })
            }
            other => Err(QueryError::Syntax {
                message: format!(
                    "expected 'nodes', 'impacted', 'path', or 'root_causes' after FIND, found {other:?}"
                ),
                line: target.span.line,
                column: target.span.column,
            }),
        }
    }

    fn parse_optional_limit(&mut self) -> Result<Option<usize>, QueryError> {
        if self.peek_keyword("LIMIT") {
            self.advance();
            let (n, span) = self.expect_usize()?;
            if n == 0 {
                return Err(QueryError::Syntax {
                    message: "LIMIT must be greater than zero".to_owned(),
                    line: span.line,
                    column: span.column,
                });
            }
            Ok(Some(n))
        } else {
            Ok(None)
        }
    }

    fn check_depth(&self, depth: usize, span: Span) -> Result<(), QueryError> {
        if depth > self.max_recursion_depth {
            return Err(QueryError::MaxRecursionDepth {
                max_depth: self.max_recursion_depth,
                line: span.line,
                column: span.column,
            });
        }
        Ok(())
    }

    /// Lowest precedence: `OR`.
    fn parse_or(&mut self, depth: usize) -> Result<Expr, QueryError> {
        self.check_depth(depth, self.peek().span)?;
        let mut lhs = self.parse_and(depth)?;
        while self.peek_keyword("OR") {
            self.advance();
            let rhs = self.parse_and(depth)?;
            lhs = Expr::Or(Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    /// Medium precedence: `AND`.
    fn parse_and(&mut self, depth: usize) -> Result<Expr, QueryError> {
        self.check_depth(depth, self.peek().span)?;
        let mut lhs = self.parse_not(depth)?;
        while self.peek_keyword("AND") {
            self.advance();
            let rhs = self.parse_not(depth)?;
            lhs = Expr::And(Box::new(lhs), Box::new(rhs));
        }
        Ok(lhs)
    }

    /// High precedence: unary `NOT`.
    fn parse_not(&mut self, depth: usize) -> Result<Expr, QueryError> {
        self.check_depth(depth, self.peek().span)?;
        if self.peek_keyword("NOT") {
            let span = self.advance().span;
            self.check_depth(depth + 1, span)?;
            let inner = self.parse_not(depth + 1)?;
            Ok(Expr::Not(Box::new(inner)))
        } else {
            self.parse_primary(depth)
        }
    }

    /// Highest precedence: parenthesized expression or atomic predicate.
    fn parse_primary(&mut self, depth: usize) -> Result<Expr, QueryError> {
        let tok = self.peek().clone();
        if tok.kind == TokenKind::LParen {
            self.advance();
            self.check_depth(depth + 1, tok.span)?;
            let inner = self.parse_or(depth + 1)?;
            let close = self.peek().clone();
            if close.kind != TokenKind::RParen {
                return Err(QueryError::Syntax {
                    message: format!("expected closing ')', found {:?}", close.kind),
                    line: close.span.line,
                    column: close.span.column,
                });
            }
            self.advance();
            return Ok(inner);
        }

        let pred = self.parse_predicate()?;
        Ok(Expr::Predicate(pred))
    }

    fn parse_predicate(&mut self) -> Result<Predicate, QueryError> {
        let field_tok = self.peek().clone();
        let TokenKind::Ident(field) = field_tok.kind else {
            return Err(QueryError::Syntax {
                message: format!(
                    "expected predicate field ('state', 'label.<key>', 'impact_count', 'in_cycle'), found {:?}",
                    field_tok.kind
                ),
                line: field_tok.span.line,
                column: field_tok.span.column,
            });
        };
        self.advance();

        if field.eq_ignore_ascii_case("state") {
            let op = self.expect_equality_op()?;
            let (raw_state, span) = self.expect_string()?;
            let state = match raw_state.to_ascii_uppercase().as_str() {
                "OK" => NodeState::Ok,
                "DEGRADED" => NodeState::Degraded,
                "DOWN" => NodeState::Down,
                _ => {
                    return Err(QueryError::Syntax {
                        message: format!(
                            "invalid state '{raw_state}', expected \"OK\", \"DEGRADED\", or \"DOWN\""
                        ),
                        line: span.line,
                        column: span.column,
                    });
                }
            };
            Ok(Predicate::State { op, value: state })
        } else if field.eq_ignore_ascii_case("label") {
            let dot = self.peek().clone();
            if dot.kind != TokenKind::Dot {
                return Err(QueryError::Syntax {
                    message: format!("expected '.' after 'label', found {:?}", dot.kind),
                    line: dot.span.line,
                    column: dot.span.column,
                });
            }
            self.advance();

            let key_tok = self.peek().clone();
            let TokenKind::Ident(key) = key_tok.kind else {
                return Err(QueryError::Syntax {
                    message: format!(
                        "expected label key after 'label.', found {:?}",
                        key_tok.kind
                    ),
                    line: key_tok.span.line,
                    column: key_tok.span.column,
                });
            };
            self.advance();

            let op = self.expect_equality_op()?;
            let (value, _) = self.expect_string()?;
            Ok(Predicate::Label { key, op, value })
        } else if field.eq_ignore_ascii_case("impact_count") {
            let op = self.expect_compare_op()?;
            let (value, _) = self.expect_usize()?;
            Ok(Predicate::ImpactCount { op, value })
        } else if field.eq_ignore_ascii_case("in_cycle") {
            let op = self.expect_equality_op()?;
            let val_tok = self.peek().clone();
            let value = match &val_tok.kind {
                TokenKind::Ident(s) if s.eq_ignore_ascii_case("true") => {
                    self.advance();
                    true
                }
                TokenKind::Ident(s) if s.eq_ignore_ascii_case("false") => {
                    self.advance();
                    false
                }
                other => {
                    return Err(QueryError::Syntax {
                        message: format!("expected boolean 'true' or 'false', found {other:?}"),
                        line: val_tok.span.line,
                        column: val_tok.span.column,
                    });
                }
            };
            Ok(Predicate::InCycle { op, value })
        } else {
            Err(QueryError::Syntax {
                message: format!(
                    "unknown predicate field '{field}', expected 'state', 'label.<key>', 'impact_count', or 'in_cycle'"
                ),
                line: field_tok.span.line,
                column: field_tok.span.column,
            })
        }
    }

    fn expect_equality_op(&mut self) -> Result<EqualityOp, QueryError> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::EqEq => {
                self.advance();
                Ok(EqualityOp::Eq)
            }
            TokenKind::NotEq => {
                self.advance();
                Ok(EqualityOp::Ne)
            }
            other => Err(QueryError::Syntax {
                message: format!("expected '==' or '!=', found {other:?}"),
                line: tok.span.line,
                column: tok.span.column,
            }),
        }
    }

    fn expect_compare_op(&mut self) -> Result<CompareOp, QueryError> {
        let tok = self.peek().clone();
        let op = match tok.kind {
            TokenKind::EqEq => CompareOp::Eq,
            TokenKind::NotEq => CompareOp::Ne,
            TokenKind::Gt => CompareOp::Gt,
            TokenKind::Ge => CompareOp::Ge,
            TokenKind::Lt => CompareOp::Lt,
            TokenKind::Le => CompareOp::Le,
            other => {
                return Err(QueryError::Syntax {
                    message: format!(
                        "expected comparison operator ('==', '!=', '>', '>=', '<', '<='), found {other:?}"
                    ),
                    line: tok.span.line,
                    column: tok.span.column,
                });
            }
        };
        self.advance();
        Ok(op)
    }
}
