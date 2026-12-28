use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Lex,
    Parse,
    Runtime,
}

impl fmt::Display for ErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ErrorKind::Lex => write!(f, "lex"),
            ErrorKind::Parse => write!(f, "parse"),
            ErrorKind::Runtime => write!(f, "runtime"),
        }
    }
}

/// An error with a 1-based source position, so every failure can point at
/// the exact line/column that caused it.
#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
    pub line: usize,
    pub col: usize,
}

impl Error {
    pub fn lex(message: impl Into<String>, line: usize, col: usize) -> Self {
        Error {
            kind: ErrorKind::Lex,
            message: message.into(),
            line,
            col,
        }
    }
    pub fn parse(message: impl Into<String>, line: usize, col: usize) -> Self {
        Error {
            kind: ErrorKind::Parse,
            message: message.into(),
            line,
            col,
        }
    }
    pub fn runtime(message: impl Into<String>, line: usize, col: usize) -> Self {
        Error {
            kind: ErrorKind::Runtime,
            message: message.into(),
            line,
            col,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} error at line {}, column {}: {}",
            self.kind, self.line, self.col, self.message
        )
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;
