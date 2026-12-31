use crate::error::QueryError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub line: usize,
    pub column: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenKind {
    Ident(String),
    StringLit(String),
    Number(u64),
    LParen,
    RParen,
    Dot,
    EqEq,
    NotEq,
    Gt,
    Ge,
    Lt,
    Le,
    Eof,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

/// Deterministic single-pass lexer tracking 1-based line and column positions.
pub fn tokenize(input: &str) -> Result<Vec<Token>, QueryError> {
    let mut tokens = Vec::new();
    let mut chars = input.chars().peekable();
    let mut line: usize = 1;
    let mut column: usize = 1;

    while let Some(&ch) = chars.peek() {
        if ch == ' ' || ch == '\t' || ch == '\r' {
            chars.next();
            column += 1;
            continue;
        }
        if ch == '\n' {
            chars.next();
            line += 1;
            column = 1;
            continue;
        }

        let span = Span { line, column };

        match ch {
            '(' => {
                chars.next();
                column += 1;
                tokens.push(Token {
                    kind: TokenKind::LParen,
                    span,
                });
            }
            ')' => {
                chars.next();
                column += 1;
                tokens.push(Token {
                    kind: TokenKind::RParen,
                    span,
                });
            }
            '.' => {
                chars.next();
                column += 1;
                tokens.push(Token {
                    kind: TokenKind::Dot,
                    span,
                });
            }
            '=' => {
                chars.next();
                column += 1;
                if chars.peek() == Some(&'=') {
                    chars.next();
                    column += 1;
                    tokens.push(Token {
                        kind: TokenKind::EqEq,
                        span,
                    });
                } else {
                    return Err(QueryError::Lex {
                        message: "expected '==' operator, found single '='".to_owned(),
                        line: span.line,
                        column: span.column,
                    });
                }
            }
            '!' => {
                chars.next();
                column += 1;
                if chars.peek() == Some(&'=') {
                    chars.next();
                    column += 1;
                    tokens.push(Token {
                        kind: TokenKind::NotEq,
                        span,
                    });
                } else {
                    return Err(QueryError::Lex {
                        message: "expected '!=' operator, found single '!' (use NOT for negation)"
                            .to_owned(),
                        line: span.line,
                        column: span.column,
                    });
                }
            }
            '>' => {
                chars.next();
                column += 1;
                if chars.peek() == Some(&'=') {
                    chars.next();
                    column += 1;
                    tokens.push(Token {
                        kind: TokenKind::Ge,
                        span,
                    });
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Gt,
                        span,
                    });
                }
            }
            '<' => {
                chars.next();
                column += 1;
                if chars.peek() == Some(&'=') {
                    chars.next();
                    column += 1;
                    tokens.push(Token {
                        kind: TokenKind::Le,
                        span,
                    });
                } else {
                    tokens.push(Token {
                        kind: TokenKind::Lt,
                        span,
                    });
                }
            }
            '"' => {
                chars.next();
                column += 1;
                let mut value = String::new();
                let mut closed = false;

                while let Some(c) = chars.next() {
                    if c == '\n' {
                        return Err(QueryError::Lex {
                            message: "unterminated string literal before newline".to_owned(),
                            line: span.line,
                            column: span.column,
                        });
                    }
                    column += 1;
                    if c == '\\' {
                        let Some(escaped) = chars.next() else {
                            return Err(QueryError::Lex {
                                message: "unterminated escape sequence in string literal"
                                    .to_owned(),
                                line: span.line,
                                column: span.column,
                            });
                        };
                        column += 1;
                        match escaped {
                            '"' => value.push('"'),
                            '\\' => value.push('\\'),
                            'n' => value.push('\n'),
                            't' => value.push('\t'),
                            other => {
                                return Err(QueryError::Lex {
                                    message: format!("unsupported escape sequence '\\{other}'"),
                                    line,
                                    column: column.saturating_sub(1),
                                });
                            }
                        }
                    } else if c == '"' {
                        closed = true;
                        break;
                    } else {
                        value.push(c);
                    }
                }

                if !closed {
                    return Err(QueryError::Lex {
                        message: "unterminated string literal".to_owned(),
                        line: span.line,
                        column: span.column,
                    });
                }

                tokens.push(Token {
                    kind: TokenKind::StringLit(value),
                    span,
                });
            }
            c if c.is_ascii_digit() => {
                let mut raw = String::new();
                while let Some(&d) = chars.peek() {
                    if d.is_ascii_digit() {
                        raw.push(d);
                        chars.next();
                        column += 1;
                    } else {
                        break;
                    }
                }
                let parsed = raw.parse::<u64>().map_err(|_| QueryError::Lex {
                    message: format!("integer literal '{raw}' overflows u64"),
                    line: span.line,
                    column: span.column,
                })?;
                tokens.push(Token {
                    kind: TokenKind::Number(parsed),
                    span,
                });
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let mut ident = String::new();
                while let Some(&id_ch) = chars.peek() {
                    if id_ch.is_ascii_alphanumeric() || id_ch == '_' || id_ch == '-' {
                        ident.push(id_ch);
                        chars.next();
                        column += 1;
                    } else {
                        break;
                    }
                }
                tokens.push(Token {
                    kind: TokenKind::Ident(ident),
                    span,
                });
            }
            unexpected => {
                return Err(QueryError::Lex {
                    message: format!("unexpected character '{unexpected}'"),
                    line: span.line,
                    column: span.column,
                });
            }
        }
    }

    tokens.push(Token {
        kind: TokenKind::Eof,
        span: Span { line, column },
    });
    Ok(tokens)
}
