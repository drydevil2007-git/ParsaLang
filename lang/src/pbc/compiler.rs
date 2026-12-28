//! ParsaLang AST -> PBC1 bytecode compiler.

use super::bytecode::*;
use super::parser::{parse, parse_expr_str, BinOp, Expr, FnDef, Program, Stmt, UnOp};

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

struct Compiler {
    consts: Vec<String>,
    globals: Vec<String>,
    fn_names: Vec<String>,
    fn_arities: Vec<usize>,
}

struct FnCtx {
    code: Vec<u8>,
    scopes: Vec<Vec<(String, u8)>>,
    nlocals: u8,
    in_main: bool,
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
    fn declare_local(&mut self, name: &str) -> Result<u8, CompileError> {
        if self.nlocals == u8::MAX {
            return err("too many local variables in function");
        }
        let slot = self.nlocals;
        self.nlocals += 1;
        self.scopes.last_mut().unwrap().push((name.to_string(), slot));
        Ok(slot)
    }
}

impl Compiler {
    fn new(prog: &Program) -> Result<Self, CompileError> {
        let mut globals = Vec::new();
        for stmt in &prog.main {
            if let Stmt::Let(name, _) = stmt {
                if globals.iter().any(|g| g == name) {
                    return err(format!("duplicate global variable '{}'", name));
                }
                if globals.len() >= u16::MAX as usize {
                    return err("too many global variables");
                }
                globals.push(name.clone());
            }
        }
        let mut fn_names = vec!["main".to_string()];
        let mut fn_arities = vec![0usize];
        for f in &prog.functions {
            if f.name == "main" {
                return err("function name 'main' is reserved");
            }
            if fn_names.iter().any(|n| n == &f.name) {
                return err(format!("duplicate function '{}'", f.name));
            }
            let mut seen_params: Vec<String> = Vec::new();
            for p in &f.params {
                if seen_params.iter().any(|x| x == p) {
                    return err(format!("duplicate parameter '{}' in '{}'", p, f.name));
                }
                seen_params.push(p.clone());
            }
            if f.params.len() > 255 {
                return err("too many parameters");
            }
            fn_names.push(f.name.clone());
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
        self.globals.iter().position(|g| g == name).map(|i| i as u16)
    }

    fn fn_index(&self, name: &str) -> Option<u16> {
        self.fn_names.iter().position(|n| n == name).map(|i| i as u16)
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

    fn resolve_var(&self, ctx: &FnCtx, name: &str) -> Result<VarRef, CompileError> {
        if let Some(slot) = ctx.lookup_local(name) {
            return Ok(VarRef::Local(slot));
        }
        if let Some(g) = self.global_index(name) {
            return Ok(VarRef::Global(g));
        }
        err(format!("undefined variable '{}'", name))
    }

    fn compile_expr(&mut self, ctx: &mut FnCtx, e: &Expr) -> Result<(), CompileError> {
        match e {
            Expr::Int(v) => {
                ctx.emit(OP_PUSH_INT);
                ctx.emit_i64(*v);
            }
            Expr::Bool(b) => {
                ctx.emit(OP_PUSH_BOOL);
                ctx.emit(if *b { 1 } else { 0 });
            }
            Expr::Str(raw) => self.compile_string(ctx, raw)?,
            Expr::Var(name) => match self.resolve_var(ctx, name)? {
                VarRef::Local(slot) => {
                    ctx.emit(OP_LOAD_LOCAL);
                    ctx.emit(slot);
                }
                VarRef::Global(g) => {
                    ctx.emit(OP_LOAD_GLOBAL);
                    ctx.emit_u16(g);
                }
            },
            Expr::Unary(op, inner) => {
                self.compile_expr(ctx, inner)?;
                ctx.emit(match op {
                    UnOp::Neg => OP_NEG,
                    UnOp::Not => OP_NOT,
                });
            }
            Expr::Binary(op, lhs, rhs) => {
                self.compile_expr(ctx, lhs)?;
                self.compile_expr(ctx, rhs)?;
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
                });
            }
            Expr::Call(name, args) => {
                let Some(idx) = self.fn_index(name) else {
                    return err(format!("unknown function '{}'", name));
                };
                if idx == 0 {
                    return err("cannot call 'main'");
                }
                let want = self.fn_arities[idx as usize];
                if args.len() != want {
                    return err(format!(
                        "function '{}' expects {} arguments, got {}",
                        name,
                        want,
                        args.len()
                    ));
                }
                for a in args {
                    self.compile_expr(ctx, a)?;
                }
                ctx.emit(OP_CALL);
                ctx.emit_u16(idx);
                ctx.emit(args.len() as u8);
            }
        }
        Ok(())
    }

    fn compile_string(&mut self, ctx: &mut FnCtx, raw: &str) -> Result<(), CompileError> {
        // Lexer markers for escaped braces.
        let mut segments: Vec<String> = Vec::new();
        let chars: Vec<char> = raw.chars().collect();
        let mut lit = String::new();
        let mut i = 0usize;
        let mut pieces = 0usize;
        while i < chars.len() {
            let c = chars[i];
            if c == '\u{E000}' {
                lit.push('{');
                i += 1;
            } else if c == '\u{E001}' {
                lit.push('}');
                i += 1;
            } else if c == '{' {
                if !lit.is_empty() {
                    segments.push(format!("\u{1}L{}", lit));
                    pieces += 1;
                    lit.clear();
                }
                let start = i + 1;
                let mut j = start;
                while j < chars.len() && chars[j] != '}' {
                    j += 1;
                }
                if j >= chars.len() {
                    return err("unterminated '{' in string interpolation");
                }
                let expr_src: String = chars[start..j].iter().collect();
                if expr_src.trim().is_empty() {
                    return err("empty string interpolation");
                }
                segments.push(format!("\u{1}E{}", expr_src));
                pieces += 1;
                i = j + 1;
            } else {
                lit.push(c);
                i += 1;
            }
        }
        if !lit.is_empty() || segments.is_empty() {
            segments.push(format!("\u{1}L{}", lit));
            pieces += 1;
        }
        if pieces > u8::MAX as usize {
            return err("too many interpolated parts in string");
        }
        for seg in &segments {
            if let Some(rest) = seg.strip_prefix("\u{1}L") {
                let idx = self.add_const(rest)?;
                ctx.emit(OP_PUSH_STR);
                ctx.emit_u16(idx);
            } else if let Some(rest) = seg.strip_prefix("\u{1}E") {
                let expr = parse_expr_str(rest, 0).map_err(|e| CompileError {
                    msg: format!("line {}: {}", e.line, e.msg),
                })?;
                self.compile_expr(ctx, &expr)?;
            }
        }
        if pieces > 1 {
            ctx.emit(OP_CONCAT);
            ctx.emit(pieces as u8);
        }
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

    fn compile_stmt(&mut self, ctx: &mut FnCtx, s: &Stmt, top_level: bool) -> Result<(), CompileError> {
        match s {
            Stmt::Let(name, init) => {
                self.compile_expr(ctx, init)?;
                if top_level && ctx.in_main {
                    let g = self
                        .global_index(name)
                        .ok_or_else(|| CompileError { msg: format!("internal: missing global '{}'", name) })?;
                    ctx.emit(OP_STORE_GLOBAL);
                    ctx.emit_u16(g);
                } else {
                    let slot = ctx.declare_local(name)?;
                    ctx.emit(OP_STORE_LOCAL);
                    ctx.emit(slot);
                }
            }
            Stmt::Assign(name, value) => {
                self.compile_expr(ctx, value)?;
                match self.resolve_var(ctx, name)? {
                    VarRef::Local(slot) => {
                        ctx.emit(OP_STORE_LOCAL);
                        ctx.emit(slot);
                    }
                    VarRef::Global(g) => {
                        ctx.emit(OP_STORE_GLOBAL);
                        ctx.emit_u16(g);
                    }
                }
            }
            Stmt::If(cond, then, else_body) => {
                self.compile_expr(ctx, cond)?;
                let jfalse = ctx.emit_jump_placeholder(OP_JMP_IF_FALSE);
                self.compile_block(ctx, then)?;
                if let Some(eb) = else_body {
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
            Stmt::While(cond, body) => {
                let start = ctx.code.len();
                self.compile_expr(ctx, cond)?;
                let jfalse = ctx.emit_jump_placeholder(OP_JMP_IF_FALSE);
                self.compile_block(ctx, body)?;
                ctx.emit(OP_JMP);
                ctx.emit_u16(start as u16);
                let end = ctx.code.len();
                ctx.patch_u16(jfalse, end);
            }
            Stmt::Return(opt) => {
                match opt {
                    Some(e) => self.compile_expr(ctx, e)?,
                    None => {
                        ctx.emit(OP_PUSH_INT);
                        ctx.emit_i64(0);
                    }
                }
                ctx.emit(OP_RET);
            }
            Stmt::Print(e) => {
                self.compile_expr(ctx, e)?;
                ctx.emit(OP_PRINT);
            }
            Stmt::ExprStmt(e) => {
                self.compile_expr(ctx, e)?;
                ctx.emit(OP_POP);
            }
        }
        Ok(())
    }

    fn compile_function(&mut self, f: &FnDef) -> Result<(Vec<u8>, u8, u8), CompileError> {
        let mut ctx = FnCtx {
            code: Vec::new(),
            scopes: vec![Vec::new()],
            nlocals: 0,
            in_main: false,
        };
        for p in &f.params {
            ctx.declare_local(p)?;
        }
        // Function body uses the parameter scope directly (no extra block).
        for s in &f.body {
            self.compile_stmt(&mut ctx, s, false)?;
        }
        ctx.emit(OP_PUSH_INT);
        ctx.emit_i64(0);
        ctx.emit(OP_RET);
        if ctx.code.len() > u16::MAX as usize {
            return err(format!("function '{}' is too large (max 65535 code bytes)", f.name));
        }
        Ok((ctx.code, f.params.len() as u8, ctx.nlocals))
    }

    fn compile_main(&mut self, main: &[Stmt]) -> Result<(Vec<u8>, u8), CompileError> {
        let mut ctx = FnCtx {
            code: Vec::new(),
            scopes: vec![Vec::new()],
            nlocals: 0,
            in_main: true,
        };
        for s in main {
            let top = matches!(s, Stmt::Let(_, _));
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

enum VarRef {
    Local(u8),
    Global(u16),
}

pub fn compile(src: &str) -> Result<Vec<u8>, CompileError> {
    let prog = parse(src).map_err(|e| CompileError { msg: format!("line {}: {}", e.line, e.msg) })?;
    let mut c = Compiler::new(&prog)?;
    let (main_code, main_nlocals) = c.compile_main(&prog.main)?;
    let mut fn_entries: Vec<(String, u8, u8, Vec<u8>)> = Vec::new();
    fn_entries.push(("main".to_string(), 0, main_nlocals, main_code));
    for f in &prog.functions {
        let (code, nparams, nlocals) = c.compile_function(f)?;
        fn_entries.push((f.name.clone(), nparams, nlocals, code));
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
        out.extend_from_slice(&(nb.len() as u16).to_le_bytes());
        out.extend_from_slice(nb);
        out.push(*nparams);
        out.push(*nlocals);
        out.extend_from_slice(&(code.len() as u32).to_le_bytes());
        out.extend_from_slice(code);
    }
    Ok(out)
}
