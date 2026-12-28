//! Tokenizer — the single frontend lexer shared by the interpreter and
//! the PBC1 compiler (M16 unification; the M15 compiler's own lexer is
//! gone). Persian is first-class here: identifiers may be Persian words
//! (including ZWNJ, e.g. `می‌خواهم`), numeric literals may use Persian or
//! Arabic-Indic digits (`۱۲۳`), and string literals are full Unicode with
//! `{expr}` interpolation. Comments: `//`, `#`, and `/* ... */`.

use crate::error::{Error, Result};

#[derive(Debug, Clone, PartialEq)]
pub enum RawStrPart {
    Lit(String),
    /// Interpolation source text plus where it started (line, col), so the
    /// parser can sub-parse it and still report correct positions.
    Expr(String, usize, usize),
}

#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    Int(i64),
    Float(f64),
    Str(Vec<RawStrPart>),
    Ident(String),
    // Keywords (English for now; Persian aliases are TBD in DESIGN.md)
    Let,
    State,
    Fn,
    If,
    Else,
    While,
    For,
    In,
    Return,
    Break,
    Continue,
    True,
    False,
    Nil,
    And,
    Or,
    Not,
    // Symbols
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    EqEq,
    NotEq,
    Lt,
    Le,
    Gt,
    Ge,
    Assign,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,
    AndAnd,
    OrOr,
    Bang,
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Semicolon,
    Colon,
    Arrow,
    DotDot,
    DotDotEq,
    Eof,
}

impl TokenKind {
    pub fn describe(&self) -> String {
        match self {
            TokenKind::Int(n) => format!("integer `{n}`"),
            TokenKind::Float(n) => format!("float `{n}`"),
            TokenKind::Str(_) => "string literal".to_string(),
            TokenKind::Ident(name) => format!("identifier `{name}`"),
            TokenKind::Eof => "end of file".to_string(),
            other => format!("`{}`", other.symbol()),
        }
    }

    fn symbol(&self) -> &'static str {
        match self {
            TokenKind::Let => "let",
            TokenKind::State => "state",
            TokenKind::Fn => "fn",
            TokenKind::If => "if",
            TokenKind::Else => "else",
            TokenKind::While => "while",
            TokenKind::For => "for",
            TokenKind::In => "in",
            TokenKind::Return => "return",
            TokenKind::Break => "break",
            TokenKind::Continue => "continue",
            TokenKind::True => "true",
            TokenKind::False => "false",
            TokenKind::Nil => "nil",
            TokenKind::And => "and",
            TokenKind::Or => "or",
            TokenKind::Not => "not",
            TokenKind::Plus => "+",
            TokenKind::Minus => "-",
            TokenKind::Star => "*",
            TokenKind::Slash => "/",
            TokenKind::Percent => "%",
            TokenKind::EqEq => "==",
            TokenKind::NotEq => "!=",
            TokenKind::Lt => "<",
            TokenKind::Le => "<=",
            TokenKind::Gt => ">",
            TokenKind::Ge => ">=",
            TokenKind::Assign => "=",
            TokenKind::PlusEq => "+=",
            TokenKind::MinusEq => "-=",
            TokenKind::StarEq => "*=",
            TokenKind::SlashEq => "/=",
            TokenKind::PercentEq => "%=",
            TokenKind::AndAnd => "&&",
            TokenKind::OrOr => "||",
            TokenKind::Bang => "!",
            TokenKind::LParen => "(",
            TokenKind::RParen => ")",
            TokenKind::LBrace => "{",
            TokenKind::RBrace => "}",
            TokenKind::LBracket => "[",
            TokenKind::RBracket => "]",
            TokenKind::Comma => ",",
            TokenKind::Semicolon => ";",
            TokenKind::Colon => ":",
            TokenKind::Arrow => "->",
            TokenKind::DotDot => "..",
            TokenKind::DotDotEq => "..=",
            _ => "?",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub line: usize,
    pub col: usize,
}

fn digit_value(c: char) -> Option<u32> {
    match c {
        '0'..='9' => Some(c as u32 - '0' as u32),
        // Persian digits ۰-۹
        '\u{06f0}'..='\u{06f9}' => Some(c as u32 - 0x06f0),
        // Arabic-Indic digits ٠-٩
        '\u{0660}'..='\u{0669}' => Some(c as u32 - 0x0660),
        _ => None,
    }
}

pub struct Lexer {
    chars: Vec<char>,
    pos: usize,
    line: usize,
    col: usize,
}

impl Lexer {
    pub fn new(source: &str) -> Self {
        Self::with_offset(source, 1, 1)
    }

    /// Start line/col at an offset — used when sub-lexing the inside of a
    /// string interpolation so error positions match the outer file.
    pub fn with_offset(source: &str, line: usize, col: usize) -> Self {
        Lexer {
            chars: source.chars().collect(),
            pos: 0,
            line,
            col,
        }
    }

    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek2(&self) -> Option<char> {
        self.chars.get(self.pos + 1).copied()
    }

    fn advance(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        if c == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(c)
    }

    fn error(&self, message: impl Into<String>, line: usize, col: usize) -> Error {
        Error::lex(message, line, col)
    }

    pub fn tokenize(&mut self) -> Result<Vec<Token>> {
        let mut tokens = Vec::new();
        loop {
            self.skip_whitespace_and_comments()?;
            let (line, col) = (self.line, self.col);
            let Some(c) = self.peek() else {
                tokens.push(Token {
                    kind: TokenKind::Eof,
                    line,
                    col,
                });
                return Ok(tokens);
            };
            let kind = if digit_value(c).is_some() {
                self.lex_number(line, col)?
            } else if c == '"' {
                TokenKind::Str(self.lex_string()?)
            } else if c.is_alphabetic() || c == '_' {
                self.lex_ident()
            } else {
                self.lex_symbol(line, col)?
            };
            tokens.push(Token { kind, line, col });
        }
    }

    fn skip_whitespace_and_comments(&mut self) -> Result<()> {
        loop {
            match self.peek() {
                Some(c) if c.is_whitespace() => {
                    self.advance();
                }
                // Line comments: `//` and `#` (the latter was the M15
                // compiler frontend's spelling; both work everywhere now
                // that there is one shared frontend).
                Some('/') if self.peek2() == Some('/') => {
                    while let Some(c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.advance();
                    }
                }
                Some('#') => {
                    while let Some(c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.advance();
                    }
                }
                Some('/') if self.peek2() == Some('*') => {
                    let (line, col) = (self.line, self.col);
                    self.advance();
                    self.advance();
                    let mut closed = false;
                    while let Some(c) = self.advance() {
                        if c == '*' && self.peek() == Some('/') {
                            self.advance();
                            closed = true;
                            break;
                        }
                    }
                    if !closed {
                        return Err(self.error("unterminated block comment", line, col));
                    }
                }
                _ => return Ok(()),
            }
        }
    }

    fn lex_number(&mut self, line: usize, col: usize) -> Result<TokenKind> {
        let mut text = String::new();
        while let Some(c) = self.peek() {
            if let Some(d) = digit_value(c) {
                text.push(char::from_digit(d, 10).unwrap());
                self.advance();
            } else if c == '_' {
                self.advance(); // digit separator, e.g. 1_000_000
            } else {
                break;
            }
        }
        let mut is_float = false;
        // Fraction: only consume '.' when a digit follows, so `1..10`
        // lexes as 1, .., 10 (a range), not as the float `1.`.
        if self.peek() == Some('.')
            && self
                .peek2()
                .map(|c| digit_value(c).is_some())
                .unwrap_or(false)
        {
            is_float = true;
            text.push('.');
            self.advance();
            while let Some(c) = self.peek() {
                if let Some(d) = digit_value(c) {
                    text.push(char::from_digit(d, 10).unwrap());
                    self.advance();
                } else if c == '_' {
                    self.advance();
                } else {
                    break;
                }
            }
        }
        if matches!(self.peek(), Some('e') | Some('E')) {
            let save = (self.pos, self.line, self.col);
            let mut exp = String::new();
            exp.push(self.advance().unwrap());
            if matches!(self.peek(), Some('+') | Some('-')) {
                exp.push(self.advance().unwrap());
            }
            if self
                .peek()
                .map(|c| digit_value(c).is_some())
                .unwrap_or(false)
            {
                is_float = true;
                while let Some(c) = self.peek() {
                    if let Some(d) = digit_value(c) {
                        exp.push(char::from_digit(d, 10).unwrap());
                        self.advance();
                    } else {
                        break;
                    }
                }
                text.push_str(&exp);
            } else {
                // Not an exponent after all (e.g. variable named `e` next to
                // a number); rewind.
                (self.pos, self.line, self.col) = save;
            }
        }
        if is_float {
            text.parse::<f64>()
                .map(TokenKind::Float)
                .map_err(|_| self.error(format!("invalid float literal `{text}`"), line, col))
        } else {
            text.parse::<i64>().map(TokenKind::Int).map_err(|_| {
                self.error(
                    format!("integer literal `{text}` is too large (max {})", i64::MAX),
                    line,
                    col,
                )
            })
        }
    }

    fn lex_ident(&mut self) -> TokenKind {
        let mut name = String::new();
        while let Some(c) = self.peek() {
            // ZWNJ (نیم‌فاصله) is allowed inside identifiers so Persian words
            // like `می‌خواهم` can be a single variable name.
            if c.is_alphanumeric() || c == '_' || c == '\u{200c}' {
                name.push(c);
                self.advance();
            } else {
                break;
            }
        }
        match name.as_str() {
            "let" => TokenKind::Let,
            "state" => TokenKind::State,
            "fn" => TokenKind::Fn,
            "if" => TokenKind::If,
            "else" => TokenKind::Else,
            "while" => TokenKind::While,
            "for" => TokenKind::For,
            "in" => TokenKind::In,
            "return" => TokenKind::Return,
            "break" => TokenKind::Break,
            "continue" => TokenKind::Continue,
            "true" => TokenKind::True,
            "false" => TokenKind::False,
            "nil" => TokenKind::Nil,
            "and" => TokenKind::And,
            "or" => TokenKind::Or,
            "not" => TokenKind::Not,
            _ => TokenKind::Ident(name),
        }
    }

    fn lex_string(&mut self) -> Result<Vec<RawStrPart>> {
        let (start_line, start_col) = (self.line, self.col);
        self.advance(); // opening quote
        let mut parts: Vec<RawStrPart> = Vec::new();
        let mut lit = String::new();
        loop {
            let (line, col) = (self.line, self.col);
            let Some(c) = self.advance() else {
                return Err(self.error("unterminated string literal", start_line, start_col));
            };
            match c {
                '"' => break,
                '\n' => {
                    return Err(self.error(
                        "unterminated string literal (newline in string; use \\n)",
                        line,
                        col,
                    ));
                }
                '\\' => {
                    let Some(esc) = self.advance() else {
                        return Err(self.error(
                            "unterminated string literal",
                            start_line,
                            start_col,
                        ));
                    };
                    match esc {
                        'n' => lit.push('\n'),
                        't' => lit.push('\t'),
                        'r' => lit.push('\r'),
                        '0' => lit.push('\0'),
                        '"' => lit.push('"'),
                        '\\' => lit.push('\\'),
                        '{' => lit.push('{'),
                        '}' => lit.push('}'),
                        other => {
                            return Err(self.error(
                                format!("unknown escape sequence `\\{other}`"),
                                line,
                                col,
                            ));
                        }
                    }
                }
                '{' => {
                    // Interpolation: scan to the matching '}', respecting
                    // nested braces and nested string literals.
                    if !lit.is_empty() {
                        parts.push(RawStrPart::Lit(std::mem::take(&mut lit)));
                    }
                    let (expr_line, expr_col) = (self.line, self.col);
                    let mut src = String::new();
                    let mut depth = 1usize;
                    loop {
                        let Some(ch) = self.peek() else {
                            return Err(self.error(
                                "unterminated interpolation `{...}` in string",
                                line,
                                col,
                            ));
                        };
                        if ch == '"' {
                            // Copy the whole nested string verbatim.
                            src.push(self.advance().unwrap());
                            loop {
                                let Some(sc) = self.advance() else {
                                    return Err(self.error(
                                        "unterminated string inside interpolation",
                                        line,
                                        col,
                                    ));
                                };
                                src.push(sc);
                                if sc == '\\' {
                                    if let Some(n) = self.advance() {
                                        src.push(n);
                                    }
                                } else if sc == '"' {
                                    break;
                                }
                            }
                            continue;
                        }
                        self.advance();
                        match ch {
                            '{' => {
                                depth += 1;
                                src.push(ch);
                            }
                            '}' => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                                src.push(ch);
                            }
                            _ => src.push(ch),
                        }
                    }
                    if src.trim().is_empty() {
                        return Err(self.error("empty interpolation `{}` in string", line, col));
                    }
                    parts.push(RawStrPart::Expr(src, expr_line, expr_col));
                }
                other => lit.push(other),
            }
        }
        if !lit.is_empty() || parts.is_empty() {
            parts.push(RawStrPart::Lit(lit));
        }
        Ok(parts)
    }

    fn lex_symbol(&mut self, line: usize, col: usize) -> Result<TokenKind> {
        let c = self.advance().unwrap();
        let next = self.peek();
        let two = |this: &mut Self, kind: TokenKind| {
            this.advance();
            kind
        };
        Ok(match (c, next) {
            ('+', Some('=')) => two(self, TokenKind::PlusEq),
            ('-', Some('=')) => two(self, TokenKind::MinusEq),
            ('-', Some('>')) => two(self, TokenKind::Arrow),
            ('*', Some('=')) => two(self, TokenKind::StarEq),
            ('/', Some('=')) => two(self, TokenKind::SlashEq),
            ('%', Some('=')) => two(self, TokenKind::PercentEq),
            ('=', Some('=')) => two(self, TokenKind::EqEq),
            ('!', Some('=')) => two(self, TokenKind::NotEq),
            ('<', Some('=')) => two(self, TokenKind::Le),
            ('>', Some('=')) => two(self, TokenKind::Ge),
            ('&', Some('&')) => two(self, TokenKind::AndAnd),
            ('|', Some('|')) => two(self, TokenKind::OrOr),
            ('.', Some('.')) => {
                self.advance();
                if self.peek() == Some('=') {
                    self.advance();
                    TokenKind::DotDotEq
                } else {
                    TokenKind::DotDot
                }
            }
            ('+', _) => TokenKind::Plus,
            ('-', _) => TokenKind::Minus,
            ('*', _) => TokenKind::Star,
            ('/', _) => TokenKind::Slash,
            ('%', _) => TokenKind::Percent,
            ('=', _) => TokenKind::Assign,
            ('!', _) => TokenKind::Bang,
            ('<', _) => TokenKind::Lt,
            ('>', _) => TokenKind::Gt,
            ('(', _) => TokenKind::LParen,
            (')', _) => TokenKind::RParen,
            ('{', _) => TokenKind::LBrace,
            ('}', _) => TokenKind::RBrace,
            ('[', _) => TokenKind::LBracket,
            (']', _) => TokenKind::RBracket,
            (',', _) => TokenKind::Comma,
            (';', _) => TokenKind::Semicolon,
            (':', _) => TokenKind::Colon,
            ('&', _) => {
                return Err(self.error("unexpected `&` (did you mean `&&` or `and`?)", line, col))
            }
            ('|', _) => {
                return Err(self.error("unexpected `|` (did you mean `||` or `or`?)", line, col))
            }
            (other, _) => {
                return Err(self.error(format!("unexpected character `{other}`"), line, col))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(src: &str) -> Vec<TokenKind> {
        Lexer::new(src)
            .tokenize()
            .unwrap()
            .into_iter()
            .map(|t| t.kind)
            .collect()
    }

    #[test]
    fn persian_digits_and_identifiers() {
        assert_eq!(
            kinds("let شمارنده = ۱۲۳"),
            vec![
                TokenKind::Let,
                TokenKind::Ident("شمارنده".to_string()),
                TokenKind::Assign,
                TokenKind::Int(123),
                TokenKind::Eof,
            ]
        );
    }

    #[test]
    fn range_is_not_a_float() {
        assert_eq!(
            kinds("1..=10"),
            vec![
                TokenKind::Int(1),
                TokenKind::DotDotEq,
                TokenKind::Int(10),
                TokenKind::Eof
            ]
        );
        assert_eq!(kinds("1.5"), vec![TokenKind::Float(1.5), TokenKind::Eof]);
    }

    #[test]
    fn comments_are_skipped() {
        assert_eq!(
            kinds("// سلام\n1 /* block */ + 2"),
            vec![
                TokenKind::Int(1),
                TokenKind::Plus,
                TokenKind::Int(2),
                TokenKind::Eof
            ]
        );
        // `#` line comments (formerly compiler-frontend only) lex the same.
        assert_eq!(
            kinds("# سلام\n1 + 2 # trailing"),
            vec![
                TokenKind::Int(1),
                TokenKind::Plus,
                TokenKind::Int(2),
                TokenKind::Eof
            ]
        );
    }
}
