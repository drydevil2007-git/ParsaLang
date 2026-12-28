//! Abstract syntax tree — the one AST both engines consume: the
//! tree-walking interpreter evaluates all of it, the PBC1 compiler
//! (`pbc::compiler`) compiles the subset the bytecode VM supports and
//! rejects the rest with a positioned error. Every node carries the
//! 1-based line/column where it started so errors can point at the source.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeAnn {
    Int,
    Float,
    Bool,
    Str,
    Array,
    Nil,
    Any,
}

impl TypeAnn {
    pub fn from_name(name: &str) -> Option<TypeAnn> {
        match name {
            "int" => Some(TypeAnn::Int),
            "float" => Some(TypeAnn::Float),
            "bool" => Some(TypeAnn::Bool),
            "string" => Some(TypeAnn::Str),
            "array" => Some(TypeAnn::Array),
            "nil" => Some(TypeAnn::Nil),
            "any" => Some(TypeAnn::Any),
            _ => None,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            TypeAnn::Int => "int",
            TypeAnn::Float => "float",
            TypeAnn::Bool => "bool",
            TypeAnn::Str => "string",
            TypeAnn::Array => "array",
            TypeAnn::Nil => "nil",
            TypeAnn::Any => "any",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub line: usize,
    pub col: usize,
}

impl Expr {
    pub fn new(kind: ExprKind, line: usize, col: usize) -> Self {
        Expr { kind, line, col }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum StrPart {
    Lit(String),
    Expr(Expr),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

impl BinOp {
    pub fn symbol(&self) -> &'static str {
        match self {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Mod => "%",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::And => "&&",
            BinOp::Or => "||",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(Vec<StrPart>),
    Nil,
    Var(String),
    Array(Vec<Expr>),
    Unary(UnOp, Box<Expr>),
    Binary(Box<Expr>, BinOp, Box<Expr>),
    Call(Box<Expr>, Vec<Expr>),
    Index(Box<Expr>, Box<Expr>),
    /// `start..end` (inclusive = false) or `start..=end` (inclusive = true).
    Range(Box<Expr>, Box<Expr>, bool),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: String,
    pub ty: Option<TypeAnn>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stmt {
    pub kind: StmtKind,
    pub line: usize,
    pub col: usize,
}

impl Stmt {
    pub fn new(kind: StmtKind, line: usize, col: usize) -> Self {
        Stmt { kind, line, col }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum StmtKind {
    /// `let x = expr` / `state x = expr` (state is an alias for now; it will
    /// mean reactive UI state once the declarative UI layer exists).
    Let {
        name: String,
        ty: Option<TypeAnn>,
        init: Option<Expr>,
    },
    /// `x = expr`, or compound `x += expr` etc. when `op` is Some.
    Assign {
        name: String,
        op: Option<BinOp>,
        value: Expr,
    },
    /// `arr[i] = expr`
    IndexAssign {
        target: Expr,
        index: Expr,
        value: Expr,
    },
    Expr(Expr),
    If {
        cond: Expr,
        then: Vec<Stmt>,
        els: Option<Vec<Stmt>>,
    },
    While {
        cond: Expr,
        body: Vec<Stmt>,
    },
    For {
        var: String,
        iter: Expr,
        body: Vec<Stmt>,
    },
    Fn {
        name: String,
        params: Vec<Param>,
        ret: Option<TypeAnn>,
        body: Vec<Stmt>,
    },
    Return(Option<Expr>),
    Break,
    Continue,
    Block(Vec<Stmt>),
}
