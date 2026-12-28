//! Recursive-descent parser producing the AST in `ast.rs` — the single
//! frontend parser shared by the interpreter and the PBC1 compiler
//! (M16 unification; the M15 compiler's own parser is gone).
//!
//! Precedence (lowest to highest):
//! `or`/`||` < `and`/`&&` < `==` `!=` < `<` `<=` `>` `>=` < `..` `..=`
//! < `+` `-` < `*` `/` `%` < unary `-` `!`/`not` < call/index.
//! Semicolons are optional statement terminators.

use crate::ast::*;
use crate::error::{Error, Result};
use crate::lexer::{Lexer, RawStrPart, Token, TokenKind};

const MAX_DEPTH: usize = 200;

pub struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    depth: usize,
}

pub fn parse(source: &str) -> Result<Vec<Stmt>> {
    let tokens = Lexer::new(source).tokenize()?;
    Parser::new(tokens).parse_program()
}

impl Parser {
    pub fn new(tokens: Vec<Token>) -> Self {
        Parser {
            tokens,
            pos: 0,
            depth: 0,
        }
    }

    fn peek(&self) -> &Token {
        &self.tokens[self.pos.min(self.tokens.len() - 1)]
    }

    fn advance(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos < self.tokens.len() - 1 {
            self.pos += 1;
        }
        tok
    }

    fn check(&self, kind: &TokenKind) -> bool {
        std::mem::discriminant(&self.peek().kind) == std::mem::discriminant(kind)
    }

    fn eat(&mut self, kind: &TokenKind) -> bool {
        if self.check(kind) {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, kind: &TokenKind, what: &str) -> Result<Token> {
        if self.check(kind) {
            Ok(self.advance())
        } else {
            let tok = self.peek();
            Err(Error::parse(
                format!("expected {what}, found {}", tok.kind.describe()),
                tok.line,
                tok.col,
            ))
        }
    }

    fn expect_ident(&mut self, what: &str) -> Result<(String, usize, usize)> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Ident(name) => {
                self.advance();
                Ok((name, tok.line, tok.col))
            }
            other => Err(Error::parse(
                format!("expected {what}, found {}", other.describe()),
                tok.line,
                tok.col,
            )),
        }
    }

    fn skip_semicolons(&mut self) {
        while self.eat(&TokenKind::Semicolon) {}
    }

    pub fn parse_program(&mut self) -> Result<Vec<Stmt>> {
        let mut stmts = Vec::new();
        self.skip_semicolons();
        while !self.check(&TokenKind::Eof) {
            stmts.push(self.parse_stmt()?);
            self.skip_semicolons();
        }
        Ok(stmts)
    }

    fn parse_block(&mut self) -> Result<Vec<Stmt>> {
        self.expect(&TokenKind::LBrace, "`{` to start a block")?;
        let mut stmts = Vec::new();
        self.skip_semicolons();
        while !self.check(&TokenKind::RBrace) {
            if self.check(&TokenKind::Eof) {
                let tok = self.peek();
                return Err(Error::parse(
                    "expected `}` to close the block, found end of file",
                    tok.line,
                    tok.col,
                ));
            }
            stmts.push(self.parse_stmt()?);
            self.skip_semicolons();
        }
        self.advance(); // }
        Ok(stmts)
    }

    fn parse_type_ann(&mut self) -> Result<Option<TypeAnn>> {
        if !self.eat(&TokenKind::Colon) {
            return Ok(None);
        }
        let (name, line, col) = self.expect_ident("a type name after `:`")?;
        match TypeAnn::from_name(&name) {
            Some(ty) => Ok(Some(ty)),
            None => Err(Error::parse(
                format!(
                    "unknown type `{name}` (known types: int, float, bool, string, array, nil, any)"
                ),
                line,
                col,
            )),
        }
    }

    fn parse_stmt(&mut self) -> Result<Stmt> {
        let tok = self.peek().clone();
        let (line, col) = (tok.line, tok.col);
        match tok.kind {
            TokenKind::Let | TokenKind::State => {
                self.advance();
                // `let mut x` is accepted for Rust familiarity; variables
                // are mutable either way in this prototype.
                if let TokenKind::Ident(name) = &self.peek().kind {
                    if name == "mut" {
                        self.advance();
                    }
                }
                let (name, _, _) = self.expect_ident("a variable name")?;
                let ty = self.parse_type_ann()?;
                let init = if self.eat(&TokenKind::Assign) {
                    Some(self.parse_expr()?)
                } else {
                    None
                };
                Ok(Stmt::new(StmtKind::Let { name, ty, init }, line, col))
            }
            TokenKind::Fn => {
                self.advance();
                let (name, _, _) = self.expect_ident("a function name after `fn`")?;
                self.expect(&TokenKind::LParen, "`(` after the function name")?;
                let mut params = Vec::new();
                if !self.check(&TokenKind::RParen) {
                    loop {
                        let (pname, _, _) = self.expect_ident("a parameter name")?;
                        let ty = self.parse_type_ann()?;
                        params.push(Param { name: pname, ty });
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                }
                self.expect(&TokenKind::RParen, "`)` after the parameters")?;
                let ret = if self.eat(&TokenKind::Arrow) {
                    let (rname, rline, rcol) = self.expect_ident("a return type after `->`")?;
                    match TypeAnn::from_name(&rname) {
                        Some(ty) => Some(ty),
                        None => {
                            return Err(Error::parse(
                                format!("unknown type `{rname}`"),
                                rline,
                                rcol,
                            ))
                        }
                    }
                } else {
                    None
                };
                let body = self.parse_block()?;
                Ok(Stmt::new(
                    StmtKind::Fn {
                        name,
                        params,
                        ret,
                        body,
                    },
                    line,
                    col,
                ))
            }
            TokenKind::If => {
                self.advance();
                let cond = self.parse_expr()?;
                let then = self.parse_block()?;
                let els = if self.eat(&TokenKind::Else) {
                    if self.check(&TokenKind::If) {
                        Some(vec![self.parse_stmt()?]) // else if ...
                    } else {
                        Some(self.parse_block()?)
                    }
                } else {
                    None
                };
                Ok(Stmt::new(StmtKind::If { cond, then, els }, line, col))
            }
            TokenKind::While => {
                self.advance();
                let cond = self.parse_expr()?;
                let body = self.parse_block()?;
                Ok(Stmt::new(StmtKind::While { cond, body }, line, col))
            }
            TokenKind::For => {
                self.advance();
                let (var, _, _) = self.expect_ident("a loop variable after `for`")?;
                self.expect(&TokenKind::In, "`in` after the loop variable")?;
                let iter = self.parse_expr()?;
                let body = self.parse_block()?;
                Ok(Stmt::new(StmtKind::For { var, iter, body }, line, col))
            }
            TokenKind::Return => {
                self.advance();
                let value = if self.check(&TokenKind::Semicolon)
                    || self.check(&TokenKind::RBrace)
                    || self.check(&TokenKind::Eof)
                {
                    None
                } else {
                    Some(self.parse_expr()?)
                };
                Ok(Stmt::new(StmtKind::Return(value), line, col))
            }
            TokenKind::Break => {
                self.advance();
                Ok(Stmt::new(StmtKind::Break, line, col))
            }
            TokenKind::Continue => {
                self.advance();
                Ok(Stmt::new(StmtKind::Continue, line, col))
            }
            TokenKind::LBrace => {
                let stmts = self.parse_block()?;
                Ok(Stmt::new(StmtKind::Block(stmts), line, col))
            }
            _ => {
                // Expression statement, assignment, or compound assignment.
                let expr = self.parse_expr()?;
                let (eline, ecol) = (expr.line, expr.col);
                let compound = match self.peek().kind {
                    TokenKind::PlusEq => Some(BinOp::Add),
                    TokenKind::MinusEq => Some(BinOp::Sub),
                    TokenKind::StarEq => Some(BinOp::Mul),
                    TokenKind::SlashEq => Some(BinOp::Div),
                    TokenKind::PercentEq => Some(BinOp::Mod),
                    _ => None,
                };
                if compound.is_some() {
                    self.advance();
                    let value = self.parse_expr()?;
                    return match expr.kind {
                        ExprKind::Var(name) => Ok(Stmt::new(
                            StmtKind::Assign {
                                name,
                                op: compound,
                                value,
                            },
                            eline,
                            ecol,
                        )),
                        _ => Err(Error::parse(
                            "compound assignment target must be a variable",
                            eline,
                            ecol,
                        )),
                    };
                }
                if self.eat(&TokenKind::Assign) {
                    let value = self.parse_expr()?;
                    return match expr.kind {
                        ExprKind::Var(name) => Ok(Stmt::new(
                            StmtKind::Assign {
                                name,
                                op: None,
                                value,
                            },
                            eline,
                            ecol,
                        )),
                        ExprKind::Index(target, index) => Ok(Stmt::new(
                            StmtKind::IndexAssign {
                                target: *target,
                                index: *index,
                                value,
                            },
                            eline,
                            ecol,
                        )),
                        _ => Err(Error::parse(
                            "assignment target must be a variable or an array element",
                            eline,
                            ecol,
                        )),
                    };
                }
                Ok(Stmt::new(StmtKind::Expr(expr), eline, ecol))
            }
        }
    }

    pub fn parse_expr(&mut self) -> Result<Expr> {
        self.parse_or()
    }

    fn parse_or(&mut self) -> Result<Expr> {
        let mut left = self.parse_and()?;
        while self.check(&TokenKind::OrOr) || self.check(&TokenKind::Or) {
            let op_tok = self.advance();
            let right = self.parse_and()?;
            left = Expr::new(
                ExprKind::Binary(Box::new(left), BinOp::Or, Box::new(right)),
                op_tok.line,
                op_tok.col,
            );
        }
        Ok(left)
    }

    fn parse_and(&mut self) -> Result<Expr> {
        let mut left = self.parse_equality()?;
        while self.check(&TokenKind::AndAnd) || self.check(&TokenKind::And) {
            let op_tok = self.advance();
            let right = self.parse_equality()?;
            left = Expr::new(
                ExprKind::Binary(Box::new(left), BinOp::And, Box::new(right)),
                op_tok.line,
                op_tok.col,
            );
        }
        Ok(left)
    }

    fn parse_equality(&mut self) -> Result<Expr> {
        let mut left = self.parse_comparison()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::EqEq => BinOp::Eq,
                TokenKind::NotEq => BinOp::Ne,
                _ => break,
            };
            let op_tok = self.advance();
            let right = self.parse_comparison()?;
            left = Expr::new(
                ExprKind::Binary(Box::new(left), op, Box::new(right)),
                op_tok.line,
                op_tok.col,
            );
        }
        Ok(left)
    }

    fn parse_comparison(&mut self) -> Result<Expr> {
        let mut left = self.parse_range()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Lt => BinOp::Lt,
                TokenKind::Le => BinOp::Le,
                TokenKind::Gt => BinOp::Gt,
                TokenKind::Ge => BinOp::Ge,
                _ => break,
            };
            let op_tok = self.advance();
            let right = self.parse_range()?;
            left = Expr::new(
                ExprKind::Binary(Box::new(left), op, Box::new(right)),
                op_tok.line,
                op_tok.col,
            );
        }
        Ok(left)
    }

    fn parse_range(&mut self) -> Result<Expr> {
        let left = self.parse_additive()?;
        let inclusive = if self.check(&TokenKind::DotDotEq) {
            Some(true)
        } else if self.check(&TokenKind::DotDot) {
            Some(false)
        } else {
            None
        };
        match inclusive {
            Some(inclusive) => {
                let op_tok = self.advance();
                let right = self.parse_additive()?;
                Ok(Expr::new(
                    ExprKind::Range(Box::new(left), Box::new(right), inclusive),
                    op_tok.line,
                    op_tok.col,
                ))
            }
            None => Ok(left),
        }
    }

    fn parse_additive(&mut self) -> Result<Expr> {
        let mut left = self.parse_multiplicative()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Plus => BinOp::Add,
                TokenKind::Minus => BinOp::Sub,
                _ => break,
            };
            let op_tok = self.advance();
            let right = self.parse_multiplicative()?;
            left = Expr::new(
                ExprKind::Binary(Box::new(left), op, Box::new(right)),
                op_tok.line,
                op_tok.col,
            );
        }
        Ok(left)
    }

    fn parse_multiplicative(&mut self) -> Result<Expr> {
        let mut left = self.parse_unary()?;
        loop {
            let op = match self.peek().kind {
                TokenKind::Star => BinOp::Mul,
                TokenKind::Slash => BinOp::Div,
                TokenKind::Percent => BinOp::Mod,
                _ => break,
            };
            let op_tok = self.advance();
            let right = self.parse_unary()?;
            left = Expr::new(
                ExprKind::Binary(Box::new(left), op, Box::new(right)),
                op_tok.line,
                op_tok.col,
            );
        }
        Ok(left)
    }

    fn parse_unary(&mut self) -> Result<Expr> {
        let tok = self.peek().clone();
        let op = match tok.kind {
            TokenKind::Minus => Some(UnOp::Neg),
            TokenKind::Bang | TokenKind::Not => Some(UnOp::Not),
            _ => None,
        };
        match op {
            Some(op) => {
                self.advance();
                self.depth += 1;
                if self.depth > MAX_DEPTH {
                    return Err(Error::parse(
                        "expression nested too deeply",
                        tok.line,
                        tok.col,
                    ));
                }
                let inner = self.parse_unary()?;
                self.depth -= 1;
                Ok(Expr::new(
                    ExprKind::Unary(op, Box::new(inner)),
                    tok.line,
                    tok.col,
                ))
            }
            None => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Result<Expr> {
        let mut expr = self.parse_primary()?;
        loop {
            let tok = self.peek().clone();
            if self.eat(&TokenKind::LParen) {
                let mut args = Vec::new();
                if !self.check(&TokenKind::RParen) {
                    loop {
                        args.push(self.parse_expr()?);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                        if self.check(&TokenKind::RParen) {
                            break; // trailing comma
                        }
                    }
                }
                self.expect(&TokenKind::RParen, "`)` after the arguments")?;
                expr = Expr::new(ExprKind::Call(Box::new(expr), args), tok.line, tok.col);
            } else if self.eat(&TokenKind::LBracket) {
                let index = self.parse_expr()?;
                self.expect(&TokenKind::RBracket, "`]` after the index")?;
                expr = Expr::new(
                    ExprKind::Index(Box::new(expr), Box::new(index)),
                    tok.line,
                    tok.col,
                );
            } else {
                break;
            }
        }
        Ok(expr)
    }

    fn parse_primary(&mut self) -> Result<Expr> {
        let tok = self.advance();
        let (line, col) = (tok.line, tok.col);
        match tok.kind {
            TokenKind::Int(n) => Ok(Expr::new(ExprKind::Int(n), line, col)),
            TokenKind::Float(n) => Ok(Expr::new(ExprKind::Float(n), line, col)),
            TokenKind::True => Ok(Expr::new(ExprKind::Bool(true), line, col)),
            TokenKind::False => Ok(Expr::new(ExprKind::Bool(false), line, col)),
            TokenKind::Nil => Ok(Expr::new(ExprKind::Nil, line, col)),
            TokenKind::Ident(name) => Ok(Expr::new(ExprKind::Var(name), line, col)),
            TokenKind::Str(raw_parts) => {
                let mut parts = Vec::new();
                for part in raw_parts {
                    match part {
                        RawStrPart::Lit(s) => parts.push(StrPart::Lit(s)),
                        RawStrPart::Expr(src, eline, ecol) => {
                            let tokens = Lexer::with_offset(&src, eline, ecol).tokenize()?;
                            let mut sub = Parser::new(tokens);
                            let expr = sub.parse_expr()?;
                            sub.expect(&TokenKind::Eof, "end of interpolation")?;
                            parts.push(StrPart::Expr(expr));
                        }
                    }
                }
                Ok(Expr::new(ExprKind::Str(parts), line, col))
            }
            TokenKind::LParen => {
                self.depth += 1;
                if self.depth > MAX_DEPTH {
                    return Err(Error::parse("expression nested too deeply", line, col));
                }
                let expr = self.parse_expr()?;
                self.depth -= 1;
                self.expect(&TokenKind::RParen, "`)` after the expression")?;
                Ok(expr)
            }
            TokenKind::LBracket => {
                let mut elems = Vec::new();
                if !self.check(&TokenKind::RBracket) {
                    loop {
                        elems.push(self.parse_expr()?);
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                        if self.check(&TokenKind::RBracket) {
                            break; // trailing comma
                        }
                    }
                }
                self.expect(&TokenKind::RBracket, "`]` after the array elements")?;
                Ok(Expr::new(ExprKind::Array(elems), line, col))
            }
            other => Err(Error::parse(
                format!("expected an expression, found {}", other.describe()),
                line,
                col,
            )),
        }
    }
}
