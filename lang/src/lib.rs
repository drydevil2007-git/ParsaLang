//! ParsaLang (working name) — the ParsaOS app language.
//! See `lang/README.md` and `lang/DESIGN.md`.
//!
//! Two engines live here: the milestone-12 tree-walking interpreter
//! (`lexer`/`parser`/`interp`, richer host prototype) and the
//! milestone-15 compiler toolchain (`pbc`: `.parsa` -> PBC1 bytecode
//! for the in-kernel VM, plus a reference host VM).

pub mod ast;
pub mod error;
pub mod interp;
pub mod lexer;
pub mod parser;
pub mod pbc;

pub use pbc::{compile, compile_file, run_bytes, CompileError, VmResult};

pub use error::{Error, Result};

use std::cell::RefCell;
use std::rc::Rc;

/// Run a program and return everything it printed. Convenience API for tests
/// and embedding; the CLI streams output instead.
///
/// Runs on a thread with a large stack: the tree-walking evaluator recurses
/// per ParsaLang call, and the call-depth limit should produce a clean
/// runtime error, never a host stack overflow.
pub fn run_source(source: &str) -> Result<String> {
    let source = source.to_string();
    std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(move || {
            let output = Rc::new(RefCell::new(String::new()));
            let sink = output.clone();
            let mut interpreter = interp::Interpreter::new(Box::new(move |text: &str| {
                sink.borrow_mut().push_str(text);
            }));
            interpreter.eval_program(&source)?;
            let result = output.borrow().clone();
            Ok(result)
        })
        .expect("failed to spawn interpreter thread")
        .join()
        .expect("interpreter thread panicked")
}
