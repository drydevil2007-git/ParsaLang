//! Milestone 15: ParsaLang bytecode VM (no_std, runs inside ParsaOS).
//!
//! Executes PBC1 bytecode produced by the host `parsac` compiler in
//! `lang/` (see `lang/src/pbc/bytecode.rs` for the format). The sample app
//! `lang/examples/hello.parsa` is compiled to `lang/examples/hello.pbc`
//! and embedded below with `include_bytes!`; the shell command `parsa`
//! runs it and prints the VM output both to the GUI terminal and to the
//! serial log (`[parsa] ...`).
//!
//! The VM is memory-safe by construction for applications: no raw
//! pointers or memory opcodes, only values on a bounded operand stack,
//! globals, per-call local frames, a 1,000,000-instruction budget, and
//! a 64 KiB output cap. All bytecode reads are bounds-checked.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

pub(crate) const HELLO_PBC: &[u8] = include_bytes!("../../../../lang/examples/hello.pbc");

const MAGIC: &[u8; 4] = b"PBC1";
const VERSION: u16 = 1;

const OP_PUSH_INT: u8 = 0x01;
const OP_PUSH_STR: u8 = 0x02;
const OP_PUSH_BOOL: u8 = 0x03;
const OP_LOAD_LOCAL: u8 = 0x04;
const OP_STORE_LOCAL: u8 = 0x05;
const OP_LOAD_GLOBAL: u8 = 0x06;
const OP_STORE_GLOBAL: u8 = 0x07;
const OP_ADD: u8 = 0x08;
const OP_SUB: u8 = 0x09;
const OP_MUL: u8 = 0x0A;
const OP_DIV: u8 = 0x0B;
const OP_MOD: u8 = 0x0C;
const OP_EQ: u8 = 0x0D;
const OP_NE: u8 = 0x0E;
const OP_LT: u8 = 0x0F;
const OP_LE: u8 = 0x10;
const OP_GT: u8 = 0x11;
const OP_GE: u8 = 0x12;
const OP_NEG: u8 = 0x13;
const OP_NOT: u8 = 0x14;
const OP_JMP: u8 = 0x15;
const OP_JMP_IF_FALSE: u8 = 0x16;
const OP_CALL: u8 = 0x17;
const OP_RET: u8 = 0x18;
const OP_PRINT: u8 = 0x19;
const OP_CONCAT: u8 = 0x1A;
const OP_POP: u8 = 0x1B;

const MAX_STACK: usize = 256;
const MAX_STEPS: u64 = 1_000_000;
const MAX_OUTPUT: usize = 64 * 1024;

#[derive(Clone, PartialEq)]
enum Value {
    Int(i64),
    Bool(bool),
    Str(String),
}

impl Value {
    fn display(&self) -> String {
        match self {
            Value::Int(v) => format!("{}", v),
            Value::Bool(b) => if *b { "true".to_string() } else { "false".to_string() },
            Value::Str(s) => s.clone(),
        }
    }
    fn truthy(&self) -> bool {
        match self {
            Value::Bool(b) => *b,
            Value::Int(i) => *i != 0,
            Value::Str(s) => !s.is_empty(),
        }
    }
    fn type_name(&self) -> &'static str {
        match self {
            Value::Int(_) => "int",
            Value::Bool(_) => "bool",
            Value::Str(_) => "str",
        }
    }
}

struct Func<'a> {
    nparams: u8,
    nlocals: u8,
    code: &'a [u8],
}

struct Program<'a> {
    entry: u16,
    globals: usize,
    strings: Vec<&'a str>,
    funcs: Vec<Func<'a>>,
}

struct Frame<'a> {
    code: &'a [u8],
    pc: usize,
    locals: Vec<Value>,
}

fn parse_u16(b: &[u8], p: &mut usize) -> Result<u16, String> {
    if *p + 2 > b.len() {
        return Err("bytecode: truncated u16".to_string());
    }
    let v = u16::from_le_bytes([b[*p], b[*p + 1]]);
    *p += 2;
    Ok(v)
}

fn parse_u32(b: &[u8], p: &mut usize) -> Result<u32, String> {
    if *p + 4 > b.len() {
        return Err("bytecode: truncated u32".to_string());
    }
    let v = u32::from_le_bytes([b[*p], b[*p + 1], b[*p + 2], b[*p + 3]]);
    *p += 4;
    Ok(v)
}

fn parse_program(bytes: &[u8]) -> Result<Program<'_>, String> {
    if bytes.len() < 16 || &bytes[0..4] != MAGIC {
        return Err("bytecode: bad magic (expected PBC1)".to_string());
    }
    let version = u16::from_le_bytes([bytes[4], bytes[5]]);
    if version != VERSION {
        return Err(format!("bytecode: unsupported version {}", version));
    }
    let entry = u16::from_le_bytes([bytes[8], bytes[9]]);
    let fn_count = u16::from_le_bytes([bytes[10], bytes[11]]) as usize;
    let global_count = u16::from_le_bytes([bytes[12], bytes[13]]) as usize;
    let str_count = u16::from_le_bytes([bytes[14], bytes[15]]) as usize;
    let mut p = 16usize;
    let mut strings: Vec<&str> = Vec::with_capacity(str_count.min(1024));
    for _ in 0..str_count {
        let len = parse_u16(bytes, &mut p)? as usize;
        if p + len > bytes.len() {
            return Err("bytecode: truncated string table".to_string());
        }
        let s = core::str::from_utf8(&bytes[p..p + len])
            .map_err(|_| "bytecode: invalid UTF-8 string".to_string())?;
        strings.push(s);
        p += len;
    }
    let mut funcs: Vec<Func> = Vec::with_capacity(fn_count.min(1024));
    for _ in 0..fn_count {
        let name_len = parse_u16(bytes, &mut p)? as usize;
        if p + name_len > bytes.len() {
            return Err("bytecode: truncated function name".to_string());
        }
        if core::str::from_utf8(&bytes[p..p + name_len]).is_err() {
            return Err("bytecode: invalid UTF-8 function name".to_string());
        }
        p += name_len;
        if p + 2 > bytes.len() {
            return Err("bytecode: truncated function header".to_string());
        }
        let nparams = bytes[p];
        let nlocals = bytes[p + 1];
        p += 2;
        let code_len = parse_u32(bytes, &mut p)? as usize;
        if p + code_len > bytes.len() {
            return Err("bytecode: truncated function code".to_string());
        }
        let code = &bytes[p..p + code_len];
        p += code_len;
        funcs.push(Func { nparams, nlocals, code });
    }
    if entry as usize >= funcs.len() {
        return Err("bytecode: entry function out of range".to_string());
    }
    Ok(Program { entry, globals: global_count, strings, funcs })
}

fn pop(stack: &mut Vec<Value>) -> Result<Value, String> {
    stack.pop().ok_or_else(|| "vm: stack underflow".to_string())
}

fn read_u8(code: &[u8], pc: &mut usize) -> Result<u8, String> {
    if *pc >= code.len() {
        return Err("vm: truncated operand".to_string());
    }
    let v = code[*pc];
    *pc += 1;
    Ok(v)
}

fn read_u16(code: &[u8], pc: &mut usize) -> Result<u16, String> {
    if *pc + 2 > code.len() {
        return Err("vm: truncated operand".to_string());
    }
    let v = u16::from_le_bytes([code[*pc], code[*pc + 1]]);
    *pc += 2;
    Ok(v)
}

fn read_i64(code: &[u8], pc: &mut usize) -> Result<i64, String> {
    if *pc + 8 > code.len() {
        return Err("vm: truncated operand".to_string());
    }
    let mut a = [0u8; 8];
    a.copy_from_slice(&code[*pc..*pc + 8]);
    *pc += 8;
    Ok(i64::from_le_bytes(a))
}

/// Run bytecode; returns (output, executed_instructions).
pub(crate) fn run(bytes: &[u8]) -> Result<(String, u64), String> {
    let prog = parse_program(bytes)?;
    let mut stack: Vec<Value> = Vec::new();
    let mut globals: Vec<Value> = vec![Value::Int(0); prog.globals];
    let mut frames: Vec<Frame> = Vec::new();
    {
        let f = &prog.funcs[prog.entry as usize];
        frames.push(Frame {
            code: f.code,
            pc: 0,
            locals: vec![Value::Int(0); f.nlocals as usize],
        });
    }
    let mut output = String::new();
    let mut steps: u64 = 0;

    while !frames.is_empty() {
        steps += 1;
        if steps > MAX_STEPS {
            return Err("vm: instruction budget exceeded".to_string());
        }
        let fi = frames.len() - 1;
        let code = frames[fi].code;
        let mut pc = frames[fi].pc;
        if pc >= code.len() {
            return Err("vm: fell off end of function".to_string());
        }
        let op = code[pc];
        pc += 1;
        let mut returned = false;
        match op {
            OP_PUSH_INT => {
                let v = read_i64(code, &mut pc)?;
                stack.push(Value::Int(v));
            }
            OP_PUSH_STR => {
                let idx = read_u16(code, &mut pc)? as usize;
                let s = *prog
                    .strings
                    .get(idx)
                    .ok_or_else(|| "vm: string index out of range".to_string())?;
                stack.push(Value::Str(s.to_string()));
            }
            OP_PUSH_BOOL => {
                let v = read_u8(code, &mut pc)? != 0;
                stack.push(Value::Bool(v));
            }
            OP_LOAD_LOCAL => {
                let slot = read_u8(code, &mut pc)? as usize;
                let v = frames[fi]
                    .locals
                    .get(slot)
                    .ok_or_else(|| "vm: local slot out of range".to_string())?
                    .clone();
                stack.push(v);
            }
            OP_STORE_LOCAL => {
                let slot = read_u8(code, &mut pc)? as usize;
                let v = pop(&mut stack)?;
                let l = frames[fi]
                    .locals
                    .get_mut(slot)
                    .ok_or_else(|| "vm: local slot out of range".to_string())?;
                *l = v;
            }
            OP_LOAD_GLOBAL => {
                let slot = read_u16(code, &mut pc)? as usize;
                let v = globals
                    .get(slot)
                    .ok_or_else(|| "vm: global slot out of range".to_string())?
                    .clone();
                stack.push(v);
            }
            OP_STORE_GLOBAL => {
                let slot = read_u16(code, &mut pc)? as usize;
                let v = pop(&mut stack)?;
                let g = globals
                    .get_mut(slot)
                    .ok_or_else(|| "vm: global slot out of range".to_string())?;
                *g = v;
            }
            OP_ADD | OP_SUB | OP_MUL | OP_DIV | OP_MOD | OP_EQ | OP_NE | OP_LT | OP_LE | OP_GT
            | OP_GE => {
                let rhs = pop(&mut stack)?;
                let lhs = pop(&mut stack)?;
                let v = match (op, &lhs, &rhs) {
                    (OP_ADD, Value::Int(a), Value::Int(b)) => Value::Int(a.wrapping_add(*b)),
                    (OP_ADD, Value::Str(a), Value::Str(b)) => {
                        Value::Str(format!("{}{}", a, b))
                    }
                    (OP_SUB, Value::Int(a), Value::Int(b)) => Value::Int(a.wrapping_sub(*b)),
                    (OP_MUL, Value::Int(a), Value::Int(b)) => Value::Int(a.wrapping_mul(*b)),
                    (OP_DIV, Value::Int(a), Value::Int(b)) => {
                        if *b == 0 {
                            return Err("vm: division by zero".to_string());
                        }
                        Value::Int(a.wrapping_div(*b))
                    }
                    (OP_MOD, Value::Int(a), Value::Int(b)) => {
                        if *b == 0 {
                            return Err("vm: modulo by zero".to_string());
                        }
                        Value::Int(a.wrapping_rem(*b))
                    }
                    (OP_EQ, a, b) => Value::Bool(a == b),
                    (OP_NE, a, b) => Value::Bool(a != b),
                    (OP_LT, Value::Int(a), Value::Int(b)) => Value::Bool(a < b),
                    (OP_LE, Value::Int(a), Value::Int(b)) => Value::Bool(a <= b),
                    (OP_GT, Value::Int(a), Value::Int(b)) => Value::Bool(a > b),
                    (OP_GE, Value::Int(a), Value::Int(b)) => Value::Bool(a >= b),
                    _ => {
                        return Err(format!(
                            "vm: type error: operator {:#x} on {} and {}",
                            op,
                            lhs.type_name(),
                            rhs.type_name()
                        ))
                    }
                };
                stack.push(v);
            }
            OP_NEG => {
                let v = pop(&mut stack)?;
                match v {
                    Value::Int(i) => stack.push(Value::Int(i.wrapping_neg())),
                    other => return Err(format!("vm: cannot negate {}", other.type_name())),
                }
            }
            OP_NOT => {
                let v = pop(&mut stack)?;
                match v {
                    Value::Bool(b) => stack.push(Value::Bool(!b)),
                    other => return Err(format!("vm: '!' expects bool, got {}", other.type_name())),
                }
            }
            OP_JMP => {
                let target = read_u16(code, &mut pc)? as usize;
                if target > code.len() {
                    return Err("vm: jump target out of range".to_string());
                }
                pc = target;
            }
            OP_JMP_IF_FALSE => {
                let target = read_u16(code, &mut pc)? as usize;
                let v = pop(&mut stack)?;
                if !v.truthy() {
                    if target > code.len() {
                        return Err("vm: jump target out of range".to_string());
                    }
                    pc = target;
                }
            }
            OP_CALL => {
                let fidx = read_u16(code, &mut pc)? as usize;
                let nargs = read_u8(code, &mut pc)? as usize;
                let callee = prog
                    .funcs
                    .get(fidx)
                    .ok_or_else(|| "vm: call target out of range".to_string())?;
                if callee.nparams as usize != nargs {
                    return Err("vm: argument count mismatch".to_string());
                }
                let mut args: Vec<Value> = Vec::with_capacity(nargs);
                for _ in 0..nargs {
                    args.push(pop(&mut stack)?);
                }
                args.reverse();
                let mut locals = vec![Value::Int(0); callee.nlocals as usize];
                for (i, a) in args.into_iter().enumerate() {
                    if i < locals.len() {
                        locals[i] = a;
                    }
                }
                let callee_code = callee.code;
                frames[fi].pc = pc;
                frames.push(Frame { code: callee_code, pc: 0, locals });
                continue;
            }
            OP_RET => {
                let result = pop(&mut stack)?;
                frames.pop();
                returned = true;
                if frames.is_empty() {
                    return Ok((output, steps));
                }
                stack.push(result);
            }
            OP_PRINT => {
                let v = pop(&mut stack)?;
                output.push_str(&v.display());
                output.push('\n');
                if output.len() > MAX_OUTPUT {
                    return Err("vm: output limit exceeded".to_string());
                }
            }
            OP_CONCAT => {
                let n = read_u8(code, &mut pc)? as usize;
                let mut parts: Vec<Value> = Vec::with_capacity(n);
                for _ in 0..n {
                    parts.push(pop(&mut stack)?);
                }
                parts.reverse();
                let mut s = String::new();
                for p in parts {
                    s.push_str(&p.display());
                }
                stack.push(Value::Str(s));
            }
            OP_POP => {
                pop(&mut stack)?;
            }
            other => return Err(format!("vm: unknown opcode {:#04x}", other)),
        }
        if !returned {
            frames[fi].pc = pc;
        }
        if stack.len() > MAX_STACK {
            return Err("vm: operand stack overflow".to_string());
        }
    }
    Ok((output, steps))
}
