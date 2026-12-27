//! Lexer for ParsaLang (milestone 15 subset).
//!
//! Newlines are whitespace; statements are separated by grammar/shape
//! (and optional `;`). Strings are double-quoted UTF-8 with escapes;
//! `{expr}` interpolation is parsed by the compiler from the literal
//! content. Identifiers allow Unicode letters (Persian included) and
//! digits (Persian digits are normalised to ASCII in numbers too).

#[derive(Debug, Clone, PartialEq)]
pub enum Tok {
    Int(i64),
    Str(String),
    Ident(String),
    Let,
    Fn,
    If,
    Else,
    While,
    Return,
    True,
    False,
    LParen,
    RParen,
    LBrace,
    RBrace,
    Comma,
    Semi,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Assign,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Bang,
    Eof,
}

#[derive(Debug, Clone)]
pub struct Token {
    pub tok: Tok,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub struct LexError {
    pub line: usize,
    pub msg: String,
}

fn digit_value(c: char) -> Option<u32> {
    match c {
        '0'..='9' => Some(c as u32 - '0' as u32),
        '\u{06F0}'..='\u{06F9}' => Some(c as u32 - 0x06F0),
        '\u{0660}'..='\u{0669}' => Some(c as u32 - 0x0660),
        _ => None,
    }
}

struct Lexer<'a> {
    chars: Vec<char>,
    pos: usize,
    line: usize,
    _src: &'a str,
}

pub fn lex(src: &str) -> Result<Vec<Token>, LexError> {
    let mut lx = Lexer {
        chars: src.chars().collect(),
        pos: 0,
        line: 1,
        _src: src,
    };
    lx.run()
}

impl<'a> Lexer<'a> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn peek2(&self) -> Option<char> {
        self.chars.get(self.pos + 1).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += 1;
        if c == '\n' {
            self.line += 1;
        }
        Some(c)
    }

    fn err<T>(&self, msg: impl Into<String>) -> Result<T, LexError> {
        Err(LexError { line: self.line, msg: msg.into() })
    }

    fn run(&mut self) -> Result<Vec<Token>, LexError> {
        let mut out = Vec::new();
        loop {
            // Skip whitespace and comments.
            loop {
                match self.peek() {
                    Some(c) if c.is_whitespace() => {
                        self.bump();
                    }
                    Some('#') => {
                        while let Some(c) = self.peek() {
                            if c == '\n' {
                                break;
                            }
                            self.bump();
                        }
                    }
                    _ => break,
                }
            }
            let line = self.line;
            let Some(c) = self.peek() else {
                out.push(Token { tok: Tok::Eof, line });
                break;
            };
            let tok = match c {
                '(' => { self.bump(); Tok::LParen }
                ')' => { self.bump(); Tok::RParen }
                '{' => { self.bump(); Tok::LBrace }
                '}' => { self.bump(); Tok::RBrace }
                ',' => { self.bump(); Tok::Comma }
                ';' => { self.bump(); Tok::Semi }
                '+' => { self.bump(); Tok::Plus }
                '-' => { self.bump(); Tok::Minus }
                '*' => { self.bump(); Tok::Star }
                '/' => { self.bump(); Tok::Slash }
                '%' => { self.bump(); Tok::Percent }
                '=' => {
                    self.bump();
                    if self.peek() == Some('=') { self.bump(); Tok::Eq } else { Tok::Assign }
                }
                '!' => {
                    self.bump();
                    if self.peek() == Some('=') { self.bump(); Tok::Ne } else { Tok::Bang }
                }
                '<' => {
                    self.bump();
                    if self.peek() == Some('=') { self.bump(); Tok::Le } else { Tok::Lt }
                }
                '>' => {
                    self.bump();
                    if self.peek() == Some('=') { self.bump(); Tok::Ge } else { Tok::Gt }
                }
                '"' => {
                    self.bump();
                    let mut s = String::new();
                    let mut closed = false;
                    while let Some(ch) = self.bump() {
                        if ch == '"' {
                            closed = true;
                            break;
                        }
                        if ch == '\\' {
                            let Some(esc) = self.bump() else {
                                return self.err("unterminated escape in string");
                            };
                            match esc {
                                'n' => s.push('\n'),
                                't' => s.push('\t'),
                                'r' => s.push('\r'),
                                '"' => s.push('"'),
                                '\\' => s.push('\\'),
                                '{' => s.push('\u{E000}'), // literal '{' marker
                                '}' => s.push('\u{E001}'), // literal '}' marker
                                other => s.push(other),
                            }
                        } else {
                            s.push(ch);
                        }
                    }
                    if !closed {
                        return self.err("unterminated string literal");
                    }
                    Tok::Str(s)
                }
                c if digit_value(c).is_some() => {
                    let mut v: i64 = 0;
                    while let Some(ch) = self.peek() {
                        let Some(d) = digit_value(ch) else { break };
                        self.bump();
                        v = match v.checked_mul(10).and_then(|x| x.checked_add(d as i64)) {
                            Some(x) => x,
                            None => return self.err("integer literal too large"),
                        };
                    }
                    Tok::Int(v)
                }
                c if c == '_' || c.is_alphabetic() => {
                    let mut name = String::new();
                    while let Some(ch) = self.peek() {
                        if ch == '_' || ch.is_alphanumeric() {
                            self.bump();
                            if let Some(d) = digit_value(ch) {
                                name.push((b'0' + d as u8) as char);
                            } else {
                                name.push(ch);
                            }
                        } else {
                            break;
                        }
                    }
                    match name.as_str() {
                        "let" | "state" => Tok::Let,
                        "fn" => Tok::Fn,
                        "if" => Tok::If,
                        "else" => Tok::Else,
                        "while" => Tok::While,
                        "return" => Tok::Return,
                        "true" => Tok::True,
                        "false" => Tok::False,
                        _ => Tok::Ident(name),
                    }
                }
                other => return self.err(format!("unexpected character '{}'", other)),
            };
            let _ = self.peek2();
            out.push(Token { tok, line });
        }
        Ok(out)
    }
}
