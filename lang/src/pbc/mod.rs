//! Compiler toolchain: `.parsa` source -> PBC1 bytecode.
//!
//! Since the M16 frontend unification there is exactly one frontend:
//! `crate::lexer` + `crate::parser` produce the shared `crate::ast`
//! tree, the tree-walking interpreter (`crate::interp`) evaluates all
//! of it, and this module's compiler (`compiler`) compiles the subset
//! of it the PBC1 VM executes — the in-kernel VM
//! (`kernel/arch/aarch64/src/vm.rs`) and the reference host VM (`vm`)
//! here. Constructs outside the compiled subset (floats, arrays,
//! closures, ...) are rejected with a positioned error naming the
//! construct; see `compiler` module docs and `lang/README.md` for the
//! exact subset. The M15 compiler's own lexer/parser are deleted.

pub mod bytecode;
pub mod compiler;
pub mod vm;

pub use compiler::{compile, CompileError};
pub use vm::{run_bytes, VmResult};

use std::fs;
use std::path::Path;

/// Compile a `.parsa` source file to PBC1 bytecode.
pub fn compile_file<P: AsRef<Path>>(path: P) -> Result<Vec<u8>, String> {
    let path = path.as_ref();
    let src =
        fs::read_to_string(path).map_err(|e| format!("cannot read {}: {}", path.display(), e))?;
    compile(&src).map_err(|e| format!("{}: {}", path.display(), e))
}
