//! Milestone 15 compiler toolchain: `.parsa` source -> PBC1 bytecode.
//!
//! This is a second, deliberately smaller frontend next to the
//! milestone-12 tree-walking interpreter (`crate::lexer` /
//! `crate::parser` / `crate::interp`): it compiles the subset of the
//! language the in-kernel VM (`kernel/arch/aarch64/src/vm.rs`)
//! executes — variables/globals, functions + recursion, `if/else`,
//! `while`, arithmetic/comparison, UTF-8 Persian strings with
//! `{expr}` interpolation, Persian identifiers and digits, `#`
//! comments. The interpreter remains the richer host prototype
//! (floats, arrays, closures, `for`, type annotations, `//`
//! comments); unifying the two frontends on one AST is future work,
//! see `lang/README.md`.

pub mod bytecode;
pub mod compiler;
pub mod lexer;
pub mod parser;
pub mod vm;

pub use compiler::{compile, CompileError};
pub use vm::{run_bytes, VmResult};

use std::fs;
use std::path::Path;

/// Compile a `.parsa` source file to PBC1 bytecode.
pub fn compile_file<P: AsRef<Path>>(path: P) -> Result<Vec<u8>, String> {
    let path = path.as_ref();
    let src = fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {}", path.display(), e))?;
    compile(&src).map_err(|e| format!("{}: {}", path.display(), e))
}
