//! Reference host VM for ParsaLang bytecode (same opcodes/format as the
//! no_std kernel VM in `kernel/arch/aarch64/src/vm.rs`).

use super::bytecode::*;

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Int(i64),
    Bool(bool),
    Str(String),
}

impl Value {
    pub fn display(&self) -> String {
        match self {
            Value::Int(v) => v.to_string(),
            Value::Bool(b) => b.to_string(),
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

#[derive(Debug, Clone)]
pub struct VmResult {
    pub output: String,
    pub instructions: u64,
}

struct Func<'a> {
    #[allow(dead_code)]
    name: String,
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

fn parse_u16(b: &[u8], p: &mut usize) -> Result<u16, String> {
    if *p + 2 > b.len() {
        return Err("bytecode: truncated u16".into());
    }
    let v = u16::from_le_bytes([b[*p], b[*p + 1]]);
    *p += 2;
    Ok(v)
}
fn parse_u32(b: &[u8], p: &mut usize) -> Result<u32, String> {
    if *p + 4 > b.len() {
        return Err("bytecode: truncated u32".into());
    }
    let v = u32::from_le_bytes([b[*p], b[*p + 1], b[*p + 2], b[*p + 3]]);
    *p += 4;
    Ok(v)
}

fn parse_program(bytes: &[u8]) -> Result<Program<'_>, String> {
    if bytes.len() < 16 || &bytes[0..4] != MAGIC {
        return Err("bytecode: bad magic (expected PBC1)".into());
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
    let mut strings = Vec::with_capacity(str_count);
    for _ in 0..str_count {
        let len = parse_u16(bytes, &mut p)? as usize;
        if p + len > bytes.len() {
            return Err("bytecode: truncated string table".into());
        }
        let s = std::str::from_utf8(&bytes[p..p + len])
            .map_err(|_| "bytecode: invalid UTF-8 string".to_string())?;
        strings.push(s);
        p += len;
    }
    let mut funcs = Vec::with_capacity(fn_count);
    for _ in 0..fn_count {
        let name_len = parse_u16(bytes, &mut p)? as usize;
        if p + name_len > bytes.len() {
            return Err("bytecode: truncated function name".into());
        }
        let name = std::str::from_utf8(&bytes[p..p + name_len])
            .map_err(|_| "bytecode: invalid UTF-8 function name".to_string())?
            .to_string();
        p += name_len;
        if p + 2 > bytes.len() {
            return Err("bytecode: truncated function header".into());
        }
        let nparams = bytes[p];
        let nlocals = bytes[p + 1];
        p += 2;
        let code_len = parse_u32(bytes, &mut p)? as usize;
        if p + code_len > bytes.len() {
            return Err("bytecode: truncated function code".into());
        }
        let code = &bytes[p..p + code_len];
        p += code_len;
        funcs.push(Func { name, nparams, nlocals, code });
    }
    if entry as usize >= funcs.len() {
        return Err("bytecode: entry function out of range".into());
    }
    Ok(Program { entry, globals: global_count, strings, funcs })
}

struct Frame<'a> {
    #[allow(dead_code)]
    func: usize,
    code: &'a [u8],
    pc: usize,
    locals: Vec<Value>,
}

const MAX_STACK: usize = 256;
const MAX_STEPS: u64 = 1_000_000;
const MAX_OUTPUT: usize = 64 * 1024;

fn pop(stack: &mut Vec<Value>) -> Result<Value, String> {
    stack.pop().ok_or_else(|| "vm: stack underflow".to_string())
}

fn read_u8(code: &[u8], pc: &mut usize) -> Result<u8, String> {
    if *pc >= code.len() {
        return Err("vm: truncated operand".into());
    }
    let v = code[*pc];
    *pc += 1;
    Ok(v)
}
fn read_u16(code: &[u8], pc: &mut usize) -> Result<u16, String> {
    if *pc + 2 > code.len() {
        return Err("vm: truncated operand".into());
    }
    let v = u16::from_le_bytes([code[*pc], code[*pc + 1]]);
    *pc += 2;
    Ok(v)
}
fn read_i64(code: &[u8], pc: &mut usize) -> Result<i64, String> {
    if *pc + 8 > code.len() {
        return Err("vm: truncated operand".into());
    }
    let mut a = [0u8; 8];
    a.copy_from_slice(&code[*pc..*pc + 8]);
    *pc += 8;
    Ok(i64::from_le_bytes(a))
}

pub fn run_bytes(bytes: &[u8]) -> Result<VmResult, String> {
    let prog = parse_program(bytes)?;
    let mut stack: Vec<Value> = Vec::new();
    let mut globals: Vec<Value> = vec![Value::Int(0); prog.globals];
    let mut frames: Vec<Frame> = Vec::new();
    {
        let f = &prog.funcs[prog.entry as usize];
        frames.push(Frame {
            func: prog.entry as usize,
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
            return Err("vm: instruction budget exceeded".into());
        }
        let fi = frames.len() - 1;
        let code = frames[fi].code;
        let mut pc = frames[fi].pc;
        if pc >= code.len() {
            return Err("vm: fell off end of function".into());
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
                    (OP_ADD, Value::Str(a), Value::Str(b)) => Value::Str(format!("{}{}", a, b)),
                    (OP_SUB, Value::Int(a), Value::Int(b)) => Value::Int(a.wrapping_sub(*b)),
                    (OP_MUL, Value::Int(a), Value::Int(b)) => Value::Int(a.wrapping_mul(*b)),
                    (OP_DIV, Value::Int(a), Value::Int(b)) => {
                        if *b == 0 {
                            return Err("vm: division by zero".into());
                        }
                        Value::Int(a.wrapping_div(*b))
                    }
                    (OP_MOD, Value::Int(a), Value::Int(b)) => {
                        if *b == 0 {
                            return Err("vm: modulo by zero".into());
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
                    return Err("vm: jump target out of range".into());
                }
                pc = target;
            }
            OP_JMP_IF_FALSE => {
                let target = read_u16(code, &mut pc)? as usize;
                let v = pop(&mut stack)?;
                if !v.truthy() {
                    if target > code.len() {
                        return Err("vm: jump target out of range".into());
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
                    return Err("vm: argument count mismatch".into());
                }
                let mut args = Vec::with_capacity(nargs);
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
                frames.push(Frame { func: fidx, code: callee_code, pc: 0, locals });
                continue;
            }
            OP_RET => {
                let result = pop(&mut stack)?;
                frames.pop();
                returned = true;
                if frames.is_empty() {
                    return Ok(VmResult { output, instructions: steps });
                }
                stack.push(result);
            }
            OP_PRINT => {
                let v = pop(&mut stack)?;
                output.push_str(&v.display());
                output.push('\n');
                if output.len() > MAX_OUTPUT {
                    return Err("vm: output limit exceeded".into());
                }
            }
            OP_CONCAT => {
                let n = read_u8(code, &mut pc)? as usize;
                let mut parts = Vec::with_capacity(n);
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
            return Err("vm: operand stack overflow".into());
        }
    }
    Ok(VmResult { output, instructions: steps })
}
