//! ParsaLang: the application language for ParsaOS (milestone 15).
//!
//! Host-side compiler (`parsac`) turns `.parsa` source into compact PBC1
//! bytecode; the same bytecode format is executed by the no_std VM in
//! `kernel/arch/aarch64/src/vm.rs` inside ParsaOS. This crate also ships
//! a reference host VM used by the test-suite to verify the compiler.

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
