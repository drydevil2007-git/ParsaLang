//! parsac — host compiler for ParsaLang.
//!
//! Usage:
//!   parsac <input.parsa> [-o output.pbc] [--run]
//!
//! With no `-o`, the output is the input path with `.pbc` instead of
//! `.parsa`. `--run` executes the compiled bytecode on the reference
//! host VM and prints its output.

use std::env;
use std::fs;
use std::path::PathBuf;
use std::process;

fn usage() -> ! {
    eprintln!("usage: parsac <input.parsa> [-o output.pbc] [--run]");
    process::exit(2);
}

fn main() {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        usage();
    }
    let mut input: Option<PathBuf> = None;
    let mut output: Option<PathBuf> = None;
    let mut run = false;
    let mut i = 0usize;
    while i < args.len() {
        match args[i].as_str() {
            "-o" => {
                i += 1;
                if i >= args.len() {
                    usage();
                }
                output = Some(PathBuf::from(&args[i]));
            }
            "--run" => run = true,
            "-h" | "--help" => usage(),
            other => {
                if input.is_some() {
                    usage();
                }
                input = Some(PathBuf::from(other));
            }
        }
        i += 1;
    }
    let Some(input) = input else { usage() };
    let output = output.unwrap_or_else(|| input.with_extension("pbc"));
    let bytes = match parsalang::compile_file(&input) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("parsac: {}", e);
            process::exit(1);
        }
    };
    if let Err(e) = fs::write(&output, &bytes) {
        eprintln!("parsac: cannot write {}: {}", output.display(), e);
        process::exit(1);
    }
    let fn_count = if bytes.len() >= 12 {
        u16::from_le_bytes([bytes[10], bytes[11]])
    } else {
        0
    };
    let str_count = if bytes.len() >= 16 {
        u16::from_le_bytes([bytes[14], bytes[15]])
    } else {
        0
    };
    println!(
        "parsac: {} -> {} ({} bytes, {} functions, {} strings)",
        input.display(),
        output.display(),
        bytes.len(),
        fn_count,
        str_count
    );
    if run {
        match parsalang::run_bytes(&bytes) {
            Ok(res) => {
                print!("{}", res.output);
                eprintln!("parsac: vm ok ({} instructions)", res.instructions);
            }
            Err(e) => {
                eprintln!("parsac: {}", e);
                process::exit(1);
            }
        }
    }
}
