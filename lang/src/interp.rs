//! Tree-walking evaluator.
//!
//! Semantics of the prototype (see `lang/README.md` for the full list):
//! - Dynamically typed at runtime, but optional type annotations
//!   (`let x: int = 1`, `fn f(a: int) -> int`) are checked when values flow
//!   in — a stand-in for the static checker + inference in DESIGN.md.
//! - Conditions must be `bool`; there is no truthiness (Rust-like safety).
//! - `&&`/`and` and `||`/`or` short-circuit and require bools.
//! - Integer overflow and division by zero are runtime errors, not wraps.
//! - Functions are closures: they capture their defining environment.

use crate::ast::*;
use crate::error::{Error, Result};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

const MAX_CALL_DEPTH: usize = 512;

#[derive(Clone)]
pub enum Value {
    Int(i64),
    Float(f64),
    Bool(bool),
    Str(String),
    Array(Rc<RefCell<Vec<Value>>>),
    Range(i64, i64, bool),
    Function(Rc<Function>),
    Builtin(&'static str),
    Nil,
}

pub struct Function {
    name: String,
    params: Vec<Param>,
    ret: Option<TypeAnn>,
    body: Rc<Vec<Stmt>>,
    env: EnvRef,
}

impl Value {
    pub fn type_name(&self) -> &'static str {
        match self {
            Value::Int(_) => "int",
            Value::Float(_) => "float",
            Value::Bool(_) => "bool",
            Value::Str(_) => "string",
            Value::Array(_) => "array",
            Value::Range(..) => "range",
            Value::Function(_) | Value::Builtin(_) => "function",
            Value::Nil => "nil",
        }
    }

    fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(n) => Some(*n as f64),
            Value::Float(n) => Some(*n),
            _ => None,
        }
    }
}

impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Value::Int(n) => write!(f, "{n}"),
            Value::Float(n) => {
                if n.fract() == 0.0 && n.is_finite() {
                    write!(f, "{n:.1}")
                } else {
                    write!(f, "{n}")
                }
            }
            Value::Bool(b) => write!(f, "{b}"),
            Value::Str(s) => write!(f, "{s}"),
            Value::Array(items) => {
                let parts: Vec<String> = items.borrow().iter().map(|v| v.to_string()).collect();
                write!(f, "[{}]", parts.join(", "))
            }
            Value::Range(start, end, inclusive) => {
                if *inclusive {
                    write!(f, "{start}..={end}")
                } else {
                    write!(f, "{start}..{end}")
                }
            }
            Value::Function(func) => write!(f, "<fn {}>", func.name),
            Value::Builtin(name) => write!(f, "<builtin {name}>"),
            Value::Nil => write!(f, "nil"),
        }
    }
}

type EnvRef = Rc<RefCell<Env>>;

struct Env {
    vars: HashMap<String, Value>,
    parent: Option<EnvRef>,
}

impl Env {
    fn root() -> EnvRef {
        Rc::new(RefCell::new(Env {
            vars: HashMap::new(),
            parent: None,
        }))
    }

    fn child(parent: &EnvRef) -> EnvRef {
        Rc::new(RefCell::new(Env {
            vars: HashMap::new(),
            parent: Some(parent.clone()),
        }))
    }

    fn define(env: &EnvRef, name: &str, value: Value) {
        env.borrow_mut().vars.insert(name.to_string(), value);
    }

    fn get(env: &EnvRef, name: &str) -> Option<Value> {
        let mut current = Some(env.clone());
        while let Some(scope) = current {
            let (found, parent) = {
                let borrowed = scope.borrow();
                (borrowed.vars.get(name).cloned(), borrowed.parent.clone())
            };
            if found.is_some() {
                return found;
            }
            current = parent;
        }
        None
    }

    /// Assign to the nearest scope that already has the variable.
    /// Returns false if no scope defines it.
    fn assign(env: &EnvRef, name: &str, value: Value) -> bool {
        let mut current = Some(env.clone());
        while let Some(scope) = current {
            let parent = {
                let mut borrowed = scope.borrow_mut();
                if borrowed.vars.contains_key(name) {
                    borrowed.vars.insert(name.to_string(), value);
                    return true;
                }
                borrowed.parent.clone()
            };
            current = parent;
        }
        false
    }
}

enum Flow {
    Normal,
    Break(usize, usize),
    Continue(usize, usize),
    Return(Value, usize, usize),
}

pub struct Interpreter {
    globals: EnvRef,
    out: Box<dyn FnMut(&str)>,
    call_depth: usize,
}

impl Interpreter {
    pub fn new(out: Box<dyn FnMut(&str)>) -> Self {
        let globals = Env::root();
        for name in ["print", "len", "str", "int", "float", "type_of", "push"] {
            Env::define(&globals, name, Value::Builtin(name));
        }
        Interpreter {
            globals,
            out,
            call_depth: 0,
        }
    }

    /// Parse and run a whole program in this interpreter's global scope
    /// (so the REPL can keep state between lines).
    pub fn eval_program(&mut self, source: &str) -> Result<()> {
        let stmts = crate::parser::parse(source)?;
        let env = self.globals.clone();
        match self.exec_block(&stmts, &env, false)? {
            Flow::Normal => Ok(()),
            Flow::Break(line, col) => Err(Error::runtime("`break` outside of a loop", line, col)),
            Flow::Continue(line, col) => {
                Err(Error::runtime("`continue` outside of a loop", line, col))
            }
            Flow::Return(_, line, col) => {
                Err(Error::runtime("`return` outside of a function", line, col))
            }
        }
    }

    fn exec_block(&mut self, stmts: &[Stmt], env: &EnvRef, scoped: bool) -> Result<Flow> {
        let env = if scoped { Env::child(env) } else { env.clone() };
        for stmt in stmts {
            match self.exec_stmt(stmt, &env)? {
                Flow::Normal => {}
                flow => return Ok(flow),
            }
        }
        Ok(Flow::Normal)
    }

    fn exec_stmt(&mut self, stmt: &Stmt, env: &EnvRef) -> Result<Flow> {
        let (line, col) = (stmt.line, stmt.col);
        match &stmt.kind {
            StmtKind::Let { name, ty, init } => {
                let value = match init {
                    Some(expr) => self.eval(expr, env)?,
                    None => Value::Nil,
                };
                let value =
                    self.check_type(*ty, value, line, col, &format!("variable `{name}`"))?;
                Env::define(env, name, value);
                Ok(Flow::Normal)
            }
            StmtKind::Assign { name, op, value } => {
                let new_value = match op {
                    None => self.eval(value, env)?,
                    Some(op) => {
                        let current = Env::get(env, name).ok_or_else(|| {
                            Error::runtime(format!("undefined variable `{name}`"), line, col)
                        })?;
                        let rhs = self.eval(value, env)?;
                        self.eval_binary(*op, current, rhs, line, col)?
                    }
                };
                if Env::assign(env, name, new_value) {
                    Ok(Flow::Normal)
                } else {
                    Err(Error::runtime(
                        format!(
                            "undefined variable `{name}` (declare it first with `let {name} = ...`)"
                        ),
                        line,
                        col,
                    ))
                }
            }
            StmtKind::IndexAssign {
                target,
                index,
                value,
            } => {
                let target_value = self.eval(target, env)?;
                let index_value = self.eval(index, env)?;
                let new_value = self.eval(value, env)?;
                match (&target_value, &index_value) {
                    (Value::Array(items), Value::Int(i)) => {
                        let mut items = items.borrow_mut();
                        if *i < 0 || (*i as usize) >= items.len() {
                            return Err(Error::runtime(
                                format!(
                                    "index {i} out of bounds for array of length {}",
                                    items.len()
                                ),
                                line,
                                col,
                            ));
                        }
                        items[*i as usize] = new_value;
                        Ok(Flow::Normal)
                    }
                    (Value::Array(_), other) => Err(Error::runtime(
                        format!("array index must be int, got {}", other.type_name()),
                        index.line,
                        index.col,
                    )),
                    (other, _) => Err(Error::runtime(
                        format!("cannot index-assign into a {}", other.type_name()),
                        line,
                        col,
                    )),
                }
            }
            StmtKind::Expr(expr) => {
                self.eval(expr, env)?;
                Ok(Flow::Normal)
            }
            StmtKind::If { cond, then, els } => {
                let cond_value = self.eval(cond, env)?;
                if self.expect_bool(&cond_value, cond, "`if` condition")? {
                    self.exec_block(then, env, true)
                } else if let Some(els) = els {
                    self.exec_block(els, env, true)
                } else {
                    Ok(Flow::Normal)
                }
            }
            StmtKind::While { cond, body } => loop {
                let cond_value = self.eval(cond, env)?;
                if !self.expect_bool(&cond_value, cond, "`while` condition")? {
                    return Ok(Flow::Normal);
                }
                match self.exec_block(body, env, true)? {
                    Flow::Normal | Flow::Continue(..) => {}
                    Flow::Break(..) => return Ok(Flow::Normal),
                    flow @ Flow::Return(..) => return Ok(flow),
                }
            },
            StmtKind::For { var, iter, body } => {
                let iter_value = self.eval(iter, env)?;
                let items: Vec<Value> = match &iter_value {
                    Value::Array(items) => items.borrow().clone(),
                    Value::Range(start, end, inclusive) => {
                        let mut values = Vec::new();
                        let mut i = *start as i128;
                        let end = *end as i128;
                        while if *inclusive { i <= end } else { i < end } {
                            values.push(Value::Int(i as i64));
                            i += 1;
                        }
                        values
                    }
                    Value::Str(s) => s.chars().map(|c| Value::Str(c.to_string())).collect(),
                    other => {
                        return Err(Error::runtime(
                            format!(
                                "cannot iterate over a {} (expected array, range, or string)",
                                other.type_name()
                            ),
                            iter.line,
                            iter.col,
                        ))
                    }
                };
                let loop_env = Env::child(env);
                for item in items {
                    Env::define(&loop_env, var, item);
                    match self.exec_block(body, &loop_env, true)? {
                        Flow::Normal | Flow::Continue(..) => {}
                        Flow::Break(..) => break,
                        flow @ Flow::Return(..) => return Ok(flow),
                    }
                }
                Ok(Flow::Normal)
            }
            StmtKind::Fn {
                name,
                params,
                ret,
                body,
            } => {
                let func = Function {
                    name: name.clone(),
                    params: params.clone(),
                    ret: *ret,
                    body: Rc::new(body.clone()),
                    env: env.clone(),
                };
                Env::define(env, name, Value::Function(Rc::new(func)));
                Ok(Flow::Normal)
            }
            StmtKind::Return(value) => {
                let value = match value {
                    Some(expr) => self.eval(expr, env)?,
                    None => Value::Nil,
                };
                Ok(Flow::Return(value, line, col))
            }
            StmtKind::Break => Ok(Flow::Break(line, col)),
            StmtKind::Continue => Ok(Flow::Continue(line, col)),
            StmtKind::Block(stmts) => self.exec_block(stmts, env, true),
        }
    }

    fn expect_bool(&self, value: &Value, expr: &Expr, what: &str) -> Result<bool> {
        match value {
            Value::Bool(b) => Ok(*b),
            other => Err(Error::runtime(
                format!("{what} must be bool, got {}", other.type_name()),
                expr.line,
                expr.col,
            )),
        }
    }

    /// Check a value against an optional annotation. `float` accepts an int
    /// and coerces it; everything else must match exactly.
    fn check_type(
        &self,
        ty: Option<TypeAnn>,
        value: Value,
        line: usize,
        col: usize,
        what: &str,
    ) -> Result<Value> {
        let Some(ty) = ty else { return Ok(value) };
        let ok = match (ty, &value) {
            (TypeAnn::Any, _) => true,
            (TypeAnn::Int, Value::Int(_)) => true,
            (TypeAnn::Float, Value::Float(_)) => true,
            (TypeAnn::Float, Value::Int(n)) => return Ok(Value::Float(*n as f64)),
            (TypeAnn::Bool, Value::Bool(_)) => true,
            (TypeAnn::Str, Value::Str(_)) => true,
            (TypeAnn::Array, Value::Array(_)) => true,
            (TypeAnn::Nil, Value::Nil) => true,
            _ => false,
        };
        if ok {
            Ok(value)
        } else {
            Err(Error::runtime(
                format!(
                    "type mismatch: {what} is declared as {}, but the value is {}",
                    ty.name(),
                    value.type_name()
                ),
                line,
                col,
            ))
        }
    }

    fn eval(&mut self, expr: &Expr, env: &EnvRef) -> Result<Value> {
        let (line, col) = (expr.line, expr.col);
        match &expr.kind {
            ExprKind::Int(n) => Ok(Value::Int(*n)),
            ExprKind::Float(n) => Ok(Value::Float(*n)),
            ExprKind::Bool(b) => Ok(Value::Bool(*b)),
            ExprKind::Nil => Ok(Value::Nil),
            ExprKind::Str(parts) => {
                let mut text = String::new();
                for part in parts {
                    match part {
                        StrPart::Lit(s) => text.push_str(s),
                        StrPart::Expr(inner) => {
                            let value = self.eval(inner, env)?;
                            text.push_str(&value.to_string());
                        }
                    }
                }
                Ok(Value::Str(text))
            }
            ExprKind::Var(name) => Env::get(env, name)
                .ok_or_else(|| Error::runtime(format!("undefined variable `{name}`"), line, col)),
            ExprKind::Array(elems) => {
                let mut values = Vec::with_capacity(elems.len());
                for elem in elems {
                    values.push(self.eval(elem, env)?);
                }
                Ok(Value::Array(Rc::new(RefCell::new(values))))
            }
            ExprKind::Unary(UnOp::Neg, inner) => match self.eval(inner, env)? {
                Value::Int(n) => n
                    .checked_neg()
                    .map(Value::Int)
                    .ok_or_else(|| Error::runtime("integer overflow", line, col)),
                Value::Float(n) => Ok(Value::Float(-n)),
                other => Err(Error::runtime(
                    format!("cannot negate a {}", other.type_name()),
                    line,
                    col,
                )),
            },
            ExprKind::Unary(UnOp::Not, inner) => {
                let value = self.eval(inner, env)?;
                Ok(Value::Bool(!self.expect_bool(
                    &value,
                    inner,
                    "`!` operand",
                )?))
            }
            ExprKind::Binary(left, BinOp::And, right) => {
                let left_value = self.eval(left, env)?;
                if !self.expect_bool(&left_value, left, "`&&` operand")? {
                    return Ok(Value::Bool(false));
                }
                let right_value = self.eval(right, env)?;
                Ok(Value::Bool(self.expect_bool(
                    &right_value,
                    right,
                    "`&&` operand",
                )?))
            }
            ExprKind::Binary(left, BinOp::Or, right) => {
                let left_value = self.eval(left, env)?;
                if self.expect_bool(&left_value, left, "`||` operand")? {
                    return Ok(Value::Bool(true));
                }
                let right_value = self.eval(right, env)?;
                Ok(Value::Bool(self.expect_bool(
                    &right_value,
                    right,
                    "`||` operand",
                )?))
            }
            ExprKind::Binary(left, op, right) => {
                let left_value = self.eval(left, env)?;
                let right_value = self.eval(right, env)?;
                self.eval_binary(*op, left_value, right_value, line, col)
            }
            ExprKind::Range(start, end, inclusive) => {
                let start_value = self.eval(start, env)?;
                let end_value = self.eval(end, env)?;
                match (start_value, end_value) {
                    (Value::Int(s), Value::Int(e)) => Ok(Value::Range(s, e, *inclusive)),
                    (a, b) => Err(Error::runtime(
                        format!(
                            "range bounds must be int, got {} and {}",
                            a.type_name(),
                            b.type_name()
                        ),
                        line,
                        col,
                    )),
                }
            }
            ExprKind::Index(target, index) => {
                let target_value = self.eval(target, env)?;
                let index_value = self.eval(index, env)?;
                match (&target_value, &index_value) {
                    (Value::Array(items), Value::Int(i)) => {
                        let items = items.borrow();
                        if *i < 0 || (*i as usize) >= items.len() {
                            Err(Error::runtime(
                                format!(
                                    "index {i} out of bounds for array of length {}",
                                    items.len()
                                ),
                                line,
                                col,
                            ))
                        } else {
                            Ok(items[*i as usize].clone())
                        }
                    }
                    (Value::Str(s), Value::Int(i)) => {
                        let chars: Vec<char> = s.chars().collect();
                        if *i < 0 || (*i as usize) >= chars.len() {
                            Err(Error::runtime(
                                format!(
                                    "index {i} out of bounds for string of length {}",
                                    chars.len()
                                ),
                                line,
                                col,
                            ))
                        } else {
                            Ok(Value::Str(chars[*i as usize].to_string()))
                        }
                    }
                    (Value::Array(_) | Value::Str(_), other) => Err(Error::runtime(
                        format!("index must be int, got {}", other.type_name()),
                        index.line,
                        index.col,
                    )),
                    (other, _) => Err(Error::runtime(
                        format!("cannot index a {}", other.type_name()),
                        line,
                        col,
                    )),
                }
            }
            ExprKind::Call(callee, args) => {
                let callee_value = self.eval(callee, env)?;
                let mut arg_values = Vec::with_capacity(args.len());
                for arg in args {
                    arg_values.push(self.eval(arg, env)?);
                }
                self.call(callee_value, arg_values, line, col)
            }
        }
    }

    fn eval_binary(
        &mut self,
        op: BinOp,
        left: Value,
        right: Value,
        line: usize,
        col: usize,
    ) -> Result<Value> {
        let mismatch = |left: &Value, right: &Value| {
            Error::runtime(
                format!(
                    "type mismatch: cannot apply `{}` to {} and {}",
                    op.symbol(),
                    left.type_name(),
                    right.type_name()
                ),
                line,
                col,
            )
        };
        match op {
            BinOp::Eq | BinOp::Ne => {
                let equal = values_equal(&left, &right);
                Ok(Value::Bool(if op == BinOp::Eq { equal } else { !equal }))
            }
            BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let ord = match (&left, &right) {
                    (Value::Str(a), Value::Str(b)) => a.partial_cmp(b),
                    _ => match (left.as_f64(), right.as_f64()) {
                        (Some(a), Some(b)) => a.partial_cmp(&b),
                        _ => None,
                    },
                };
                match ord {
                    Some(ord) => Ok(Value::Bool(match op {
                        BinOp::Lt => ord == std::cmp::Ordering::Less,
                        BinOp::Le => ord != std::cmp::Ordering::Greater,
                        BinOp::Gt => ord == std::cmp::Ordering::Greater,
                        _ => ord != std::cmp::Ordering::Less,
                    })),
                    None => Err(mismatch(&left, &right)),
                }
            }
            BinOp::Add => match (&left, &right) {
                (Value::Str(a), Value::Str(b)) => Ok(Value::Str(format!("{a}{b}"))),
                (Value::Int(a), Value::Int(b)) => a
                    .checked_add(*b)
                    .map(Value::Int)
                    .ok_or_else(|| Error::runtime("integer overflow", line, col)),
                _ => match (left.as_f64(), right.as_f64()) {
                    (Some(a), Some(b)) => Ok(Value::Float(a + b)),
                    _ => Err(mismatch(&left, &right)),
                },
            },
            BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod => {
                if let (Value::Int(a), Value::Int(b)) = (&left, &right) {
                    let (a, b) = (*a, *b);
                    let result = match op {
                        BinOp::Sub => a.checked_sub(b),
                        BinOp::Mul => a.checked_mul(b),
                        BinOp::Div => {
                            if b == 0 {
                                return Err(Error::runtime("division by zero", line, col));
                            }
                            a.checked_div(b)
                        }
                        BinOp::Mod => {
                            if b == 0 {
                                return Err(Error::runtime("division by zero", line, col));
                            }
                            a.checked_rem(b)
                        }
                        _ => unreachable!(),
                    };
                    return result
                        .map(Value::Int)
                        .ok_or_else(|| Error::runtime("integer overflow", line, col));
                }
                match (left.as_f64(), right.as_f64()) {
                    (Some(a), Some(b)) => {
                        if (op == BinOp::Div || op == BinOp::Mod) && b == 0.0 {
                            return Err(Error::runtime("division by zero", line, col));
                        }
                        Ok(Value::Float(match op {
                            BinOp::Sub => a - b,
                            BinOp::Mul => a * b,
                            BinOp::Div => a / b,
                            _ => a % b,
                        }))
                    }
                    _ => Err(mismatch(&left, &right)),
                }
            }
            BinOp::And | BinOp::Or => unreachable!("handled with short-circuit in eval"),
        }
    }

    fn call(&mut self, callee: Value, args: Vec<Value>, line: usize, col: usize) -> Result<Value> {
        match callee {
            Value::Builtin(name) => self.call_builtin(name, args, line, col),
            Value::Function(func) => {
                if args.len() != func.params.len() {
                    return Err(Error::runtime(
                        format!(
                            "function `{}` expects {} argument(s), got {}",
                            func.name,
                            func.params.len(),
                            args.len()
                        ),
                        line,
                        col,
                    ));
                }
                if self.call_depth >= MAX_CALL_DEPTH {
                    return Err(Error::runtime(
                        format!(
                            "call depth limit ({MAX_CALL_DEPTH}) exceeded — infinite recursion?"
                        ),
                        line,
                        col,
                    ));
                }
                let scope = Env::child(&func.env);
                for (param, arg) in func.params.iter().zip(args) {
                    let arg = self.check_type(
                        param.ty,
                        arg,
                        line,
                        col,
                        &format!("parameter `{}` of `{}`", param.name, func.name),
                    )?;
                    Env::define(&scope, &param.name, arg);
                }
                self.call_depth += 1;
                let body = func.body.clone();
                let result = self.exec_block(&body, &scope, false);
                self.call_depth -= 1;
                let value = match result? {
                    Flow::Return(value, _, _) => value,
                    Flow::Normal => Value::Nil,
                    Flow::Break(bline, bcol) => {
                        return Err(Error::runtime("`break` outside of a loop", bline, bcol))
                    }
                    Flow::Continue(cline, ccol) => {
                        return Err(Error::runtime("`continue` outside of a loop", cline, ccol))
                    }
                };
                self.check_type(
                    func.ret,
                    value,
                    line,
                    col,
                    &format!("return value of `{}`", func.name),
                )
            }
            other => Err(Error::runtime(
                format!(
                    "cannot call a {} (only functions are callable)",
                    other.type_name()
                ),
                line,
                col,
            )),
        }
    }

    fn call_builtin(
        &mut self,
        name: &str,
        args: Vec<Value>,
        line: usize,
        col: usize,
    ) -> Result<Value> {
        let arity = |expected: usize| -> Result<()> {
            if args.len() == expected {
                Ok(())
            } else {
                Err(Error::runtime(
                    format!(
                        "`{name}` expects {expected} argument(s), got {}",
                        args.len()
                    ),
                    line,
                    col,
                ))
            }
        };
        match name {
            "print" => {
                let parts: Vec<String> = args.iter().map(|v| v.to_string()).collect();
                (self.out)(&format!("{}\n", parts.join(" ")));
                Ok(Value::Nil)
            }
            "len" => {
                arity(1)?;
                match &args[0] {
                    Value::Str(s) => Ok(Value::Int(s.chars().count() as i64)),
                    Value::Array(items) => Ok(Value::Int(items.borrow().len() as i64)),
                    Value::Range(start, end, inclusive) => {
                        let n = if *inclusive {
                            end - start + 1
                        } else {
                            end - start
                        };
                        Ok(Value::Int(n.max(0)))
                    }
                    other => Err(Error::runtime(
                        format!(
                            "`len` needs a string, array, or range, got {}",
                            other.type_name()
                        ),
                        line,
                        col,
                    )),
                }
            }
            "str" => {
                arity(1)?;
                Ok(Value::Str(args[0].to_string()))
            }
            "int" => {
                arity(1)?;
                match &args[0] {
                    Value::Int(n) => Ok(Value::Int(*n)),
                    Value::Float(n) => Ok(Value::Int(*n as i64)),
                    Value::Bool(b) => Ok(Value::Int(if *b { 1 } else { 0 })),
                    Value::Str(s) => s.trim().parse::<i64>().map(Value::Int).map_err(|_| {
                        Error::runtime(format!("cannot convert string \"{s}\" to int"), line, col)
                    }),
                    other => Err(Error::runtime(
                        format!("cannot convert {} to int", other.type_name()),
                        line,
                        col,
                    )),
                }
            }
            "float" => {
                arity(1)?;
                match &args[0] {
                    Value::Int(n) => Ok(Value::Float(*n as f64)),
                    Value::Float(n) => Ok(Value::Float(*n)),
                    Value::Str(s) => s.trim().parse::<f64>().map(Value::Float).map_err(|_| {
                        Error::runtime(format!("cannot convert string \"{s}\" to float"), line, col)
                    }),
                    other => Err(Error::runtime(
                        format!("cannot convert {} to float", other.type_name()),
                        line,
                        col,
                    )),
                }
            }
            "type_of" => {
                arity(1)?;
                Ok(Value::Str(args[0].type_name().to_string()))
            }
            "push" => {
                arity(2)?;
                match &args[0] {
                    Value::Array(items) => {
                        items.borrow_mut().push(args[1].clone());
                        Ok(Value::Nil)
                    }
                    other => Err(Error::runtime(
                        format!("`push` needs an array, got {}", other.type_name()),
                        line,
                        col,
                    )),
                }
            }
            _ => unreachable!("unknown builtin {name}"),
        }
    }
}

fn values_equal(left: &Value, right: &Value) -> bool {
    match (left, right) {
        (Value::Int(a), Value::Int(b)) => a == b,
        (Value::Bool(a), Value::Bool(b)) => a == b,
        (Value::Str(a), Value::Str(b)) => a == b,
        (Value::Nil, Value::Nil) => true,
        (Value::Array(a), Value::Array(b)) => {
            let (a, b) = (a.borrow(), b.borrow());
            a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| values_equal(x, y))
        }
        (Value::Range(a1, a2, a3), Value::Range(b1, b2, b3)) => a1 == b1 && a2 == b2 && a3 == b3,
        _ => match (left.as_f64(), right.as_f64()) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        },
    }
}
