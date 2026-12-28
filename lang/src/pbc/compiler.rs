//! ParsaLang AST -> PBC1 bytecode compiler.
//!
//! Since the M16 frontend unification this consumes the *shared* AST
//! (`crate::ast`, produced by `crate::lexer` + `crate::parser`) — the
//! same tree the interpreter evaluates. There is no second lexer/parser
//! anymore. The compiler compiles the subset of the language the PBC1
//! VM (host reference VM here, no_std VM in the kernel) can execute and
//! rejects everything else with a positioned `line L, column C:` error
//! naming the unsupported construct, instead of silently miscompiling.
//!
//! Compiled subset: `let`/`state` with an initializer (top-level =
//! globals, in functions/blocks = local slots), top-level `fn` with
//! recursion and `return`, assignment and compound assignment
//! (`+= -= *= /= %=`), `if`/`else if`/`else`, `while`, `for x in a..b`
//! / `a..=b` over a range, `break`/`continue`, bare blocks,
//! `print(...)` as a statement (any number of arguments, space
//! separated like the interpreter), expression statements; int/bool/
//! string values, `+ - * / %`, comparisons, `&&`/`||`/`and`/`or`
//! (short-circuit), unary `-`/`!`/`not`, string concatenation and
//! `{expr}` interpolation; `int`/`bool`/`string`/`any` type
//! annotations are accepted and erased (not checked — the interpreter
//! checks them at runtime, a static checker is future work).
//!
//! Not compiled (clean error, interpreter-only for now): floats,
//! arrays and indexing, closures / nested `fn` / first-class functions,
//! `for` over arrays/strings, ranges as values, `nil`, variables
//! without an initializer, `float`/`array`/`nil` annotations, builtins
//! other than statement `print` (`len`, `str`, ...), `print` used as
//! an expression.
//!
//! Bytecode emission order is unchanged from M15 (main first, then
//! functions in source order; string constants in first-use order), so
//! recompiling `examples/hello.parsa` still produces the checked-in
//! `examples/hello.pbc` byte for byte.

use super::bytecode::*;
use crate::ast::{BinOp, Expr, ExprKind, Param, Stmt, StmtKind, StrPart, TypeAnn, UnOp};

#[derive(Debug, Clone)]
pub struct CompileError {
    pub msg: String,
}

impl std::fmt::Display for CompileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.msg)
    }
}

impl std::error::Error for CompileError {}

fn err<T>(msg: impl Into<String>) -> Result<T, CompileError> {
    Err(CompileError { msg: msg.into() })
}

/// An error pointing at a source position, e.g.
/// `line 2, column 9: unsupported in compiled subset: float literal ...`.
fn err_at<T>(line: usize, col: usize, msg: impl Into<String>) -> Result<T, CompileError> {
    Err(CompileError {
        msg: format!("line {line}, column {col}: {}", msg.into()),
    })
}

/// Builtins the interpreter provides. Only statement `print(...)` is in
/// the compiled subset; the rest get a named unsupported error.
const BUILTINS: [&str; 7] = ["print", "len", "str", "int", "float", "type_of", "push"];

/// A top-level function declaration lifted out of the shared AST.
/// Top-level `fn`s are hoisted by the compiler (callable from anywhere
/// in the program); the interpreter instead defines them in order.
struct FnDef<'a> {
    name: &'a str,
    params: &'a [Param],
    ret: Option<TypeAnn>,
    body: &'a [Stmt],
    line: usize,
    col: usize,
}

struct Compiler {
    consts: Vec<String>,
    globals: Vec<String>,
    fn_names: Vec<String>,
    fn_arities: Vec<usize>,
}

/// One enclosing loop, for `break`/`continue` jump patching.
struct LoopCtx {
    /// Jump-operand positions to patch to just past the loop.
    break_patches: Vec<usize>,
    /// Jump-operand positions to patch to the continue target, when it
    /// is not known yet (`for` increment section). `while` knows its
    /// continue target (the condition) up front and jumps directly.
    continue_patches: Vec<usize>,
    continue_target: Option<usize>,
}

struct FnCtx {
    code: Vec<u8>,
    scopes: Vec<Vec<(String, u8)>>,
    nlocals: u8,
    in_main: bool,
    loops: Vec<LoopCtx>,
}

impl FnCtx {
    fn emit(&mut self, b: u8) {
        self.code.push(b);
    }
    fn emit_u16(&mut self, v: u16) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }
    fn emit_i64(&mut self, v: i64) {
        self.code.extend_from_slice(&v.to_le_bytes());
    }
    fn emit_jump_placeholder(&mut self, op: u8) -> usize {
        self.emit(op);
        let pos = self.code.len();
        self.emit_u16(0);
        pos
    }
    fn patch_u16(&mut self, pos: usize, target: usize) {
        let t = target as u16;
        self.code[pos..pos + 2].copy_from_slice(&t.to_le_bytes());
    }
    fn push_scope(&mut self) {
        self.scopes.push(Vec::new());
    }
    fn pop_scope(&mut self) {
        self.scopes.pop();
    }
    fn lookup_local(&self, name: &str) -> Option<u8> {
        for scope in self.scopes.iter().rev() {
            for (n, slot) in scope.iter().rev() {
                if n == name {
                    return Some(*slot);
                }
            }
        }
        None
    }
    fn declare_local(&mut self, name: &str, line: usize, col: usize) -> Result<u8, CompileError> {
        if self.nlocals == u8::MAX {
            return err_at(line, col, "too many local variables in function");
        }
        let slot = self.nlocals;
        self.nlocals += 1;
        self.scopes
            .last_mut()
            .unwrap()
            .push((name.to_string(), slot));
        Ok(slot)
    }
}

enum VarRef {
    Local(u8),
    Global(u16),
}

impl VarRef {
    fn emit_load(&self, ctx: &mut FnCtx) {
        match self {
            VarRef::Local(slot) => {
                ctx.emit(OP_LOAD_LOCAL);
                ctx.emit(*slot);
            }
            VarRef::Global(g) => {
                ctx.emit(OP_LOAD_GLOBAL);
                ctx.emit_u16(*g);
            }
        }
    }
    fn emit_store(&self, ctx: &mut FnCtx) {
        match self {
            VarRef::Local(slot) => {
                ctx.emit(OP_STORE_LOCAL);
                ctx.emit(*slot);
            }
            VarRef::Global(g) => {
                ctx.emit(OP_STORE_GLOBAL);
                ctx.emit_u16(*g);
            }
        }
    }
}

/// `int`/`bool`/`string`/`any` annotations are erased; the VM has no
/// float/array/nil values, so those annotations are unsupported.
fn check_annotation(
    ty: Option<TypeAnn>,
    line: usize,
    col: usize,
    what: &str,
) -> Result<(), CompileError> {
    match ty {
        None | Some(TypeAnn::Int | TypeAnn::Bool | TypeAnn::Str | TypeAnn::Any) => Ok(()),
        Some(ty) => err_at(
            line,
            col,
            format!(
                "unsupported in compiled subset: `{}` type annotation on {what} \
                 (the PBC1 VM has int/bool/string values only; the interpreter supports it)",
                ty.name()
            ),
        ),
    }
}

impl Compiler {
    fn new(main: &[&Stmt], functions: &[FnDef]) -> Result<Self, CompileError> {
        let mut globals = Vec::new();
        for stmt in main {
            if let StmtKind::Let { name, .. } = &stmt.kind {
                if globals.iter().any(|g| g == name) {
                    return err_at(
                        stmt.line,
                        stmt.col,
                        format!("duplicate global variable `{name}`"),
                    );
                }
                if globals.len() >= u16::MAX as usize {
                    return err("too many global variables");
                }
                globals.push(name.clone());
            }
        }
        let mut fn_names = vec!["main".to_string()];
        let mut fn_arities = vec![0usize];
        for f in functions {
            if f.name == "main" {
                return err_at(f.line, f.col, "function name `main` is reserved");
            }
            if f.name == "print" {
                return err_at(
                    f.line,
                    f.col,
                    "function name `print` is reserved for the builtin in the compiled subset",
                );
            }
            if fn_names.iter().any(|n| n == f.name) {
                return err_at(f.line, f.col, format!("duplicate function `{}`", f.name));
            }
            if globals.iter().any(|g| g == f.name) {
                return err_at(
                    f.line,
                    f.col,
                    format!(
                        "function `{}` has the same name as a global variable; \
                         rename one of them for the compiled subset",
                        f.name
                    ),
                );
            }
            check_annotation(
                f.ret,
                f.line,
                f.col,
                &format!("return value of `{}`", f.name),
            )?;
            let mut seen_params: Vec<&str> = Vec::new();
            for p in f.params {
                if seen_params.contains(&p.name.as_str()) {
                    return err_at(
                        f.line,
                        f.col,
                        format!("duplicate parameter `{}` in `{}`", p.name, f.name),
                    );
                }
                check_annotation(
                    p.ty,
                    f.line,
                    f.col,
                    &format!("parameter `{}` of `{}`", p.name, f.name),
                )?;
                seen_params.push(&p.name);
            }
            if f.params.len() > 255 {
                return err_at(f.line, f.col, "too many parameters");
            }
            fn_names.push(f.name.to_string());
            fn_arities.push(f.params.len());
        }
        if fn_names.len() > u16::MAX as usize {
            return err("too many functions");
        }
        Ok(Compiler {
            consts: Vec::new(),
            globals,
            fn_names,
            fn_arities,
        })
    }

    fn global_index(&self, name: &str) -> Option<u16> {
        self.globals
            .iter()
            .position(|g| g == name)
            .map(|i| i as u16)
    }

    fn fn_index(&self, name: &str) -> Option<u16> {
        self.fn_names
            .iter()
            .position(|n| n == name)
            .map(|i| i as u16)
    }

    fn add_const(&mut self, s: &str) -> Result<u16, CompileError> {
        if let Some(i) = self.consts.iter().position(|c| c == s) {
            return Ok(i as u16);
        }
        if self.consts.len() >= u16::MAX as usize {
            return err("too many string constants");
        }
        self.consts.push(s.to_string());
        Ok((self.consts.len() - 1) as u16)
    }

    fn emit_push_str(&mut self, ctx: &mut FnCtx, s: &str) -> Result<(), CompileError> {
        let idx = self.add_const(s)?;
        ctx.emit(OP_PUSH_STR);
        ctx.emit_u16(idx);
        Ok(())
    }

    /// Resolve a variable read/write. Locals shadow globals; a name
    /// that only exists as a function/builtin is a named unsupported
    /// error rather than a bare "undefined".
    fn resolve_var(
        &self,
        ctx: &FnCtx,
        name: &str,
        line: usize,
        col: usize,
    ) -> Result<VarRef, CompileError> {
        if let Some(slot) = ctx.lookup_local(name) {
            return Ok(VarRef::Local(slot));
        }
        if let Some(g) = self.global_index(name) {
            return Ok(VarRef::Global(g));
        }
        if self.fn_index(name).is_some() {
            return err_at(
                line,
                col,
                format!(
                    "unsupported in compiled subset: function `{name}` used as a value \
                     (first-class functions/closures are interpreter-only for now)"
                ),
            );
        }
        if BUILTINS.contains(&name) {
            return err_at(
                line,
                col,
                format!(
                    "unsupported in compiled subset: builtin `{name}` used as a value \
                     (only `print(...)` statements compile)"
                ),
            );
        }
        err_at(line, col, format!("undefined variable `{name}`"))
    }

    fn compile_expr(&mut self, ctx: &mut FnCtx, e: &Expr) -> Result<(), CompileError> {
        let (line, col) = (e.line, e.col);
        match &e.kind {
            ExprKind::Int(v) => {
                ctx.emit(OP_PUSH_INT);
                ctx.emit_i64(*v);
            }
            ExprKind::Bool(b) => {
                ctx.emit(OP_PUSH_BOOL);
                ctx.emit(if *b { 1 } else { 0 });
            }
            ExprKind::Str(parts) => self.compile_string(ctx, parts, line, col)?,
            ExprKind::Var(name) => {
                self.resolve_var(ctx, name, line, col)?.emit_load(ctx);
            }
            ExprKind::Unary(op, inner) => {
                self.compile_expr(ctx, inner)?;
                ctx.emit(match op {
                    UnOp::Neg => OP_NEG,
                    UnOp::Not => OP_NOT,
                });
            }
            // Short-circuit logic: the right side only runs when the
            // left does not decide the result, like the interpreter.
            // `NOT; NOT` normalises each operand to a checked bool
            // (the VM's `!` rejects non-bools), so the result is
            // always a bool and non-bool operands error at runtime.
            ExprKind::Binary(left, BinOp::And, right) => {
                self.compile_expr(ctx, left)?;
                ctx.emit(OP_NOT);
                ctx.emit(OP_NOT);
                let jfalse = ctx.emit_jump_placeholder(OP_JMP_IF_FALSE);
                self.compile_expr(ctx, right)?;
                ctx.emit(OP_NOT);
                ctx.emit(OP_NOT);
                let jend = ctx.emit_jump_placeholder(OP_JMP);
                let false_start = ctx.code.len();
                ctx.patch_u16(jfalse, false_start);
                ctx.emit(OP_PUSH_BOOL);
                ctx.emit(0);
                let end = ctx.code.len();
                ctx.patch_u16(jend, end);
            }
            ExprKind::Binary(left, BinOp::Or, right) => {
                self.compile_expr(ctx, left)?;
                ctx.emit(OP_NOT);
                ctx.emit(OP_NOT);
                let jfalse = ctx.emit_jump_placeholder(OP_JMP_IF_FALSE);
                ctx.emit(OP_PUSH_BOOL);
                ctx.emit(1);
                let jend = ctx.emit_jump_placeholder(OP_JMP);
                let right_start = ctx.code.len();
                ctx.patch_u16(jfalse, right_start);
                self.compile_expr(ctx, right)?;
                ctx.emit(OP_NOT);
                ctx.emit(OP_NOT);
                let end = ctx.code.len();
                ctx.patch_u16(jend, end);
            }
            ExprKind::Binary(left, op, right) => {
                self.compile_expr(ctx, left)?;
                self.compile_expr(ctx, right)?;
                ctx.emit(match op {
                    BinOp::Add => OP_ADD,
                    BinOp::Sub => OP_SUB,
                    BinOp::Mul => OP_MUL,
                    BinOp::Div => OP_DIV,
                    BinOp::Mod => OP_MOD,
                    BinOp::Eq => OP_EQ,
                    BinOp::Ne => OP_NE,
                    BinOp::Lt => OP_LT,
                    BinOp::Le => OP_LE,
                    BinOp::Gt => OP_GT,
                    BinOp::Ge => OP_GE,
                    BinOp::And | BinOp::Or => unreachable!("handled above"),
                });
            }
            ExprKind::Call(callee, args) => self.compile_call(ctx, callee, args, line, col)?,
            ExprKind::Float(v) => {
                return err_at(
                    line,
                    col,
                    format!(
                        "unsupported in compiled subset: float literal `{v}` \
                         (the PBC1 VM has int/bool/string values only; \
                         the interpreter supports floats)"
                    ),
                );
            }
            ExprKind::Nil => {
                return err_at(
                    line,
                    col,
                    "unsupported in compiled subset: `nil` literal \
                     (the PBC1 VM has int/bool/string values only; \
                     the interpreter supports `nil`)",
                );
            }
            ExprKind::Array(_) => {
                return err_at(
                    line,
                    col,
                    "unsupported in compiled subset: array literal `[...]` \
                     (arrays are interpreter-only for now)",
                );
            }
            ExprKind::Index(_, _) => {
                return err_at(
                    line,
                    col,
                    "unsupported in compiled subset: indexing `a[i]` \
                     (arrays and string indexing are interpreter-only for now)",
                );
            }
            ExprKind::Range(_, _, _) => {
                return err_at(
                    line,
                    col,
                    "unsupported in compiled subset: range value `a..b` \
                     outside a `for` loop header \
                     (ranges as values are interpreter-only for now)",
                );
            }
        }
        Ok(())
    }

    fn compile_call(
        &mut self,
        ctx: &mut FnCtx,
        callee: &Expr,
        args: &[Expr],
        line: usize,
        col: usize,
    ) -> Result<(), CompileError> {
        let ExprKind::Var(name) = &callee.kind else {
            return err_at(
                line,
                col,
                "unsupported in compiled subset: calling a value that is not a named \
                 top-level function (closures/first-class functions are \
                 interpreter-only for now)",
            );
        };
        // A variable shadowing the name wins in the interpreter, so
        // calling it is a first-class-function call, not a direct call.
        if ctx.lookup_local(name).is_some() || self.global_index(name).is_some() {
            return err_at(
                line,
                col,
                format!(
                    "unsupported in compiled subset: calling variable `{name}` \
                     (first-class functions/closures are interpreter-only for now)"
                ),
            );
        }
        if name == "print" {
            return err_at(
                line,
                col,
                "unsupported in compiled subset: `print(...)` used as an expression \
                 (it compiles only as a statement)",
            );
        }
        let Some(idx) = self.fn_index(name) else {
            if BUILTINS.contains(&name.as_str()) {
                return err_at(
                    line,
                    col,
                    format!(
                        "unsupported in compiled subset: builtin `{name}(...)` \
                         (only `print(...)` statements compile; \
                         the interpreter provides `{name}`)"
                    ),
                );
            }
            return err_at(line, col, format!("unknown function `{name}`"));
        };
        if idx == 0 {
            return err_at(line, col, "cannot call `main`");
        }
        let want = self.fn_arities[idx as usize];
        if args.len() != want {
            return err_at(
                line,
                col,
                format!(
                    "function `{name}` expects {want} arguments, got {}",
                    args.len()
                ),
            );
        }
        for a in args {
            self.compile_expr(ctx, a)?;
        }
        ctx.emit(OP_CALL);
        ctx.emit_u16(idx);
        ctx.emit(args.len() as u8);
        Ok(())
    }

    /// String literal with `{expr}` interpolation parts (already parsed
    /// by the shared frontend). Emission matches M15: one push per
    /// part, then `OP_CONCAT n` when there is more than one part. One
    /// deliberate fix over M15: a lone `"{x}"` also gets `OP_CONCAT 1`
    /// so the literal is always a string, like the interpreter (M15
    /// kept `x`'s type, so `let s = "{5}"` was an int when compiled
    /// and a string when interpreted). No checked-in bytecode uses a
    /// lone interpolation, so `hello.pbc` is unaffected.
    fn compile_string(
        &mut self,
        ctx: &mut FnCtx,
        parts: &[StrPart],
        line: usize,
        col: usize,
    ) -> Result<(), CompileError> {
        if parts.len() > u8::MAX as usize {
            return err_at(line, col, "too many interpolated parts in string");
        }
        if parts.is_empty() {
            return self.emit_push_str(ctx, "");
        }
        for part in parts {
            match part {
                StrPart::Lit(s) => self.emit_push_str(ctx, s)?,
                StrPart::Expr(inner) => self.compile_expr(ctx, inner)?,
            }
        }
        if parts.len() > 1 || matches!(parts[0], StrPart::Expr(_)) {
            ctx.emit(OP_CONCAT);
            ctx.emit(parts.len() as u8);
        }
        Ok(())
    }

    /// `print(...)` statement: any number of arguments, space-separated
    /// with a trailing newline, matching the interpreter. A single
    /// argument emits exactly the M15 sequence (expr, `OP_PRINT`).
    fn compile_print(&mut self, ctx: &mut FnCtx, args: &[Expr]) -> Result<(), CompileError> {
        match args {
            [] => self.emit_push_str(ctx, "")?,
            [only] => self.compile_expr(ctx, only)?,
            [first, rest @ ..] => {
                self.compile_expr(ctx, first)?;
                for arg in rest {
                    self.emit_push_str(ctx, " ")?;
                    self.compile_expr(ctx, arg)?;
                    ctx.emit(OP_CONCAT);
                    ctx.emit(3);
                }
            }
        }
        ctx.emit(OP_PRINT);
        Ok(())
    }

    fn compile_block(&mut self, ctx: &mut FnCtx, stmts: &[Stmt]) -> Result<(), CompileError> {
        ctx.push_scope();
        for s in stmts {
            self.compile_stmt(ctx, s, false)?;
        }
        ctx.pop_scope();
        Ok(())
    }

    fn compile_stmt(
        &mut self,
        ctx: &mut FnCtx,
        s: &Stmt,
        top_level: bool,
    ) -> Result<(), CompileError> {
        let (line, col) = (s.line, s.col);
        match &s.kind {
            StmtKind::Let { name, ty, init } => {
                check_annotation(*ty, line, col, &format!("variable `{name}`"))?;
                let Some(init) = init else {
                    return err_at(
                        line,
                        col,
                        format!(
                            "unsupported in compiled subset: variable `{name}` without \
                             an initializer (it would start as `nil`, which the PBC1 VM \
                             has no value for); give it a starting value"
                        ),
                    );
                };
                self.compile_expr(ctx, init)?;
                if top_level && ctx.in_main {
                    let g = self.global_index(name).ok_or_else(|| CompileError {
                        msg: format!("internal: missing global `{name}`"),
                    })?;
                    ctx.emit(OP_STORE_GLOBAL);
                    ctx.emit_u16(g);
                } else {
                    let slot = ctx.declare_local(name, line, col)?;
                    ctx.emit(OP_STORE_LOCAL);
                    ctx.emit(slot);
                }
            }
            StmtKind::Assign { name, op, value } => match op {
                None => {
                    self.compile_expr(ctx, value)?;
                    self.resolve_var(ctx, name, line, col)?.emit_store(ctx);
                }
                Some(op) => {
                    // Read the current value before evaluating the
                    // right side, like the interpreter (`x += f()`
                    // where `f` mutates `x`).
                    let target = self.resolve_var(ctx, name, line, col)?;
                    target.emit_load(ctx);
                    self.compile_expr(ctx, value)?;
                    ctx.emit(match op {
                        BinOp::Add => OP_ADD,
                        BinOp::Sub => OP_SUB,
                        BinOp::Mul => OP_MUL,
                        BinOp::Div => OP_DIV,
                        BinOp::Mod => OP_MOD,
                        _ => unreachable!("parser only produces compound arithmetic ops"),
                    });
                    target.emit_store(ctx);
                }
            },
            StmtKind::IndexAssign { .. } => {
                return err_at(
                    line,
                    col,
                    "unsupported in compiled subset: index assignment `a[i] = ...` \
                     (arrays are interpreter-only for now)",
                );
            }
            StmtKind::Expr(expr) => {
                // `print(...)` as a statement is the one builtin call
                // that compiles — unless a variable shadows `print`,
                // in which case it is a first-class call (error via
                // compile_call).
                let print_args = match &expr.kind {
                    ExprKind::Call(callee, args)
                        if matches!(&callee.kind, ExprKind::Var(n) if n == "print")
                            && ctx.lookup_local("print").is_none()
                            && self.global_index("print").is_none() =>
                    {
                        Some(args)
                    }
                    _ => None,
                };
                match print_args {
                    Some(args) => self.compile_print(ctx, args)?,
                    None => {
                        self.compile_expr(ctx, expr)?;
                        ctx.emit(OP_POP);
                    }
                }
            }
            StmtKind::If { cond, then, els } => {
                self.compile_expr(ctx, cond)?;
                let jfalse = ctx.emit_jump_placeholder(OP_JMP_IF_FALSE);
                self.compile_block(ctx, then)?;
                if let Some(eb) = els {
                    let jend = ctx.emit_jump_placeholder(OP_JMP);
                    let else_start = ctx.code.len();
                    ctx.patch_u16(jfalse, else_start);
                    self.compile_block(ctx, eb)?;
                    let end = ctx.code.len();
                    ctx.patch_u16(jend, end);
                } else {
                    let end = ctx.code.len();
                    ctx.patch_u16(jfalse, end);
                }
            }
            StmtKind::While { cond, body } => {
                let start = ctx.code.len();
                self.compile_expr(ctx, cond)?;
                let jfalse = ctx.emit_jump_placeholder(OP_JMP_IF_FALSE);
                ctx.loops.push(LoopCtx {
                    break_patches: Vec::new(),
                    continue_patches: Vec::new(),
                    continue_target: Some(start),
                });
                let result = self.compile_block(ctx, body);
                let loop_ctx = ctx.loops.pop().unwrap();
                result?;
                ctx.emit(OP_JMP);
                ctx.emit_u16(start as u16);
                let end = ctx.code.len();
                ctx.patch_u16(jfalse, end);
                for pos in loop_ctx.break_patches {
                    ctx.patch_u16(pos, end);
                }
            }
            StmtKind::For { var, iter, body } => {
                self.compile_for(ctx, var, iter, body, line, col)?;
            }
            StmtKind::Fn { name, .. } => {
                // Top-level `fn`s were lifted out before codegen, so
                // any `fn` reaching here is nested.
                return err_at(
                    line,
                    col,
                    format!(
                        "unsupported in compiled subset: nested function declaration \
                         `{name}` (closures are interpreter-only for now); \
                         move it to the top level"
                    ),
                );
            }
            StmtKind::Return(opt) => {
                match opt {
                    Some(e) => self.compile_expr(ctx, e)?,
                    None => {
                        ctx.emit(OP_PUSH_INT);
                        ctx.emit_i64(0);
                    }
                }
                ctx.emit(OP_RET);
            }
            StmtKind::Break => {
                if ctx.loops.is_empty() {
                    return err_at(line, col, "`break` outside of a loop");
                }
                let pos = ctx.emit_jump_placeholder(OP_JMP);
                ctx.loops.last_mut().unwrap().break_patches.push(pos);
            }
            StmtKind::Continue => {
                let Some(loop_ctx) = ctx.loops.last() else {
                    return err_at(line, col, "`continue` outside of a loop");
                };
                match loop_ctx.continue_target {
                    Some(target) => {
                        ctx.emit(OP_JMP);
                        ctx.emit_u16(target as u16);
                    }
                    None => {
                        let pos = ctx.emit_jump_placeholder(OP_JMP);
                        ctx.loops.last_mut().unwrap().continue_patches.push(pos);
                    }
                }
            }
            StmtKind::Block(stmts) => {
                self.compile_block(ctx, stmts)?;
            }
        }
        Ok(())
    }

    /// `for var in start..end` / `start..=end`, desugared to a hidden
    /// counter + hidden end (both evaluated once, start first, like
    /// the interpreter) copied into the loop variable each iteration —
    /// so assigning to `var` in the body does not affect iteration,
    /// matching the interpreter. The inclusive form checks
    /// `counter == end` before incrementing, so `..=i64::MAX` cannot
    /// wrap around.
    fn compile_for(
        &mut self,
        ctx: &mut FnCtx,
        var: &str,
        iter: &Expr,
        body: &[Stmt],
        line: usize,
        col: usize,
    ) -> Result<(), CompileError> {
        let ExprKind::Range(start, end, inclusive) = &iter.kind else {
            return err_at(
                iter.line,
                iter.col,
                "unsupported in compiled subset: `for` over a non-range value \
                 (only `for i in a..b` / `a..=b` compile; iterating arrays and \
                 strings is interpreter-only for now)",
            );
        };
        ctx.push_scope();
        let result = (|| {
            self.compile_expr(ctx, start)?;
            let counter = ctx.declare_local("\0for-counter", line, col)?;
            ctx.emit(OP_STORE_LOCAL);
            ctx.emit(counter);
            self.compile_expr(ctx, end)?;
            let end_slot = ctx.declare_local("\0for-end", line, col)?;
            ctx.emit(OP_STORE_LOCAL);
            ctx.emit(end_slot);
            let var_slot = ctx.declare_local(var, line, col)?;

            let loop_start = ctx.code.len();
            ctx.emit(OP_LOAD_LOCAL);
            ctx.emit(counter);
            ctx.emit(OP_LOAD_LOCAL);
            ctx.emit(end_slot);
            ctx.emit(if *inclusive { OP_LE } else { OP_LT });
            let jfalse = ctx.emit_jump_placeholder(OP_JMP_IF_FALSE);
            ctx.emit(OP_LOAD_LOCAL);
            ctx.emit(counter);
            ctx.emit(OP_STORE_LOCAL);
            ctx.emit(var_slot);

            ctx.loops.push(LoopCtx {
                break_patches: Vec::new(),
                continue_patches: Vec::new(),
                continue_target: None,
            });
            let body_result = self.compile_block(ctx, body);
            let loop_ctx = ctx.loops.pop().unwrap();
            body_result?;

            // Continue target: the increment section.
            let increment = ctx.code.len();
            for pos in &loop_ctx.continue_patches {
                ctx.patch_u16(*pos, increment);
            }
            let mut end_patches = loop_ctx.break_patches;
            end_patches.push(jfalse);
            if *inclusive {
                ctx.emit(OP_LOAD_LOCAL);
                ctx.emit(counter);
                ctx.emit(OP_LOAD_LOCAL);
                ctx.emit(end_slot);
                ctx.emit(OP_EQ);
                let jinc = ctx.emit_jump_placeholder(OP_JMP_IF_FALSE);
                end_patches.push(ctx.emit_jump_placeholder(OP_JMP));
                let inc_start = ctx.code.len();
                ctx.patch_u16(jinc, inc_start);
            }
            ctx.emit(OP_LOAD_LOCAL);
            ctx.emit(counter);
            ctx.emit(OP_PUSH_INT);
            ctx.emit_i64(1);
            ctx.emit(OP_ADD);
            ctx.emit(OP_STORE_LOCAL);
            ctx.emit(counter);
            ctx.emit(OP_JMP);
            ctx.emit_u16(loop_start as u16);
            let end_pos = ctx.code.len();
            for pos in end_patches {
                ctx.patch_u16(pos, end_pos);
            }
            Ok(())
        })();
        ctx.pop_scope();
        result
    }

    fn compile_function(&mut self, f: &FnDef) -> Result<(Vec<u8>, u8, u8), CompileError> {
        let mut ctx = FnCtx {
            code: Vec::new(),
            scopes: vec![Vec::new()],
            nlocals: 0,
            in_main: false,
            loops: Vec::new(),
        };
        for p in f.params {
            ctx.declare_local(&p.name, f.line, f.col)?;
        }
        // Function body uses the parameter scope directly (no extra block).
        for s in f.body {
            self.compile_stmt(&mut ctx, s, false)?;
        }
        ctx.emit(OP_PUSH_INT);
        ctx.emit_i64(0);
        ctx.emit(OP_RET);
        if ctx.code.len() > u16::MAX as usize {
            return err_at(
                f.line,
                f.col,
                format!("function `{}` is too large (max 65535 code bytes)", f.name),
            );
        }
        Ok((ctx.code, f.params.len() as u8, ctx.nlocals))
    }

    fn compile_main(&mut self, main: &[&Stmt]) -> Result<(Vec<u8>, u8), CompileError> {
        let mut ctx = FnCtx {
            code: Vec::new(),
            scopes: vec![Vec::new()],
            nlocals: 0,
            in_main: true,
            loops: Vec::new(),
        };
        for s in main {
            let top = matches!(s.kind, StmtKind::Let { .. });
            self.compile_stmt(&mut ctx, s, top)?;
        }
        ctx.emit(OP_PUSH_INT);
        ctx.emit_i64(0);
        ctx.emit(OP_RET);
        if ctx.code.len() > u16::MAX as usize {
            return err("top-level program is too large (max 65535 code bytes)");
        }
        Ok((ctx.code, ctx.nlocals))
    }
}

pub fn compile(src: &str) -> Result<Vec<u8>, CompileError> {
    // One shared frontend: the same lexer/parser/AST the interpreter
    // uses. Lex/parse errors already carry line + column.
    let program = crate::parser::parse(src).map_err(|e| CompileError { msg: e.to_string() })?;
    // Split top-level `fn` declarations (hoisted, in source order)
    // from the main body (everything else, in source order).
    let mut main: Vec<&Stmt> = Vec::new();
    let mut functions: Vec<FnDef> = Vec::new();
    for stmt in &program {
        match &stmt.kind {
            StmtKind::Fn {
                name,
                params,
                ret,
                body,
            } => functions.push(FnDef {
                name,
                params,
                ret: *ret,
                body,
                line: stmt.line,
                col: stmt.col,
            }),
            _ => main.push(stmt),
        }
    }
    let mut c = Compiler::new(&main, &functions)?;
    // Main compiles before the functions (M15 order), so string
    // constants are numbered by first use in main, then in functions.
    let (main_code, main_nlocals) = c.compile_main(&main)?;
    let mut fn_entries: Vec<(String, u8, u8, Vec<u8>)> = Vec::new();
    fn_entries.push(("main".to_string(), 0, main_nlocals, main_code));
    for f in &functions {
        let (code, nparams, nlocals) = c.compile_function(f)?;
        fn_entries.push((f.name.to_string(), nparams, nlocals, code));
    }
    if fn_entries.len() > u16::MAX as usize {
        return err("too many functions");
    }
    if c.consts.len() > u16::MAX as usize {
        return err("too many string constants");
    }
    if c.globals.len() > u16::MAX as usize {
        return err("too many globals");
    }
    let mut out = Vec::new();
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // flags
    out.extend_from_slice(&0u16.to_le_bytes()); // entry = main
    out.extend_from_slice(&(fn_entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(c.globals.len() as u16).to_le_bytes());
    out.extend_from_slice(&(c.consts.len() as u16).to_le_bytes());
    for s in &c.consts {
        let b = s.as_bytes();
        if b.len() > u16::MAX as usize {
            return err("string constant too long");
        }
        out.extend_from_slice(&(b.len() as u16).to_le_bytes());
        out.extend_from_slice(b);
    }
    for (name, nparams, nlocals, code) in &fn_entries {
        let nb = name.as_bytes();
        if nb.len() > u16::MAX as usize {
            return err("function name too long");
        }
        out.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        out.extend_from_slice(nb);
        out.push(*nparams);
        out.push(*nlocals);
        out.extend_from_slice(&(code.len() as u32).to_le_bytes());
        out.extend_from_slice(code);
    }
    Ok(out)
}
