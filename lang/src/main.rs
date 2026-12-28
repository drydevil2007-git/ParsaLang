//! ParsaLang CLI: `parsalang file.parsa`, `parsalang -e 'code'`,
//! `parsalang -` (stdin), or bare `parsalang` for a REPL.

use parsalang::interp::Interpreter;
use std::io::{BufRead, Read, Write};

const USAGE: &str = "\
ParsaLang (working name) — ParsaOS app language prototype

Usage:
  parsalang <file.parsa>   run a program file
  parsalang -e '<code>'    run code given on the command line
  parsalang -              run a program read from stdin
  parsalang                start the REPL
  parsalang --help         show this help
  parsalang --version      show the version

Examples are in lang/examples/ (try: cargo run -- examples/counter.parsa)";

fn stdout_interpreter() -> Interpreter {
    Interpreter::new(Box::new(|text: &str| {
        print!("{text}");
        let _ = std::io::stdout().flush();
    }))
}

fn run_source(source: &str) -> i32 {
    let mut interpreter = stdout_interpreter();
    match interpreter.eval_program(source) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("error: {err}");
            1
        }
    }
}

/// Rough balance check so the REPL knows to wait for more lines when a block
/// or bracket is still open. Ignores brackets inside strings and comments.
fn is_complete(source: &str) -> bool {
    let mut depth = 0i32;
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                while let Some(sc) = chars.next() {
                    if sc == '\\' {
                        chars.next();
                    } else if sc == '"' {
                        break;
                    }
                }
            }
            '/' if chars.peek() == Some(&'/') => {
                for sc in chars.by_ref() {
                    if sc == '\n' {
                        break;
                    }
                }
            }
            '#' => {
                for sc in chars.by_ref() {
                    if sc == '\n' {
                        break;
                    }
                }
            }
            '{' | '(' | '[' => depth += 1,
            '}' | ')' | ']' => depth -= 1,
            _ => {}
        }
    }
    depth <= 0
}

fn repl() -> i32 {
    println!(
        "ParsaLang {} — REPL (Ctrl-D to exit)",
        env!("CARGO_PKG_VERSION")
    );
    println!("Try:  print(\"سلام دنیا\")");
    let stdin = std::io::stdin();
    let mut interpreter = stdout_interpreter();
    let mut buffer = String::new();
    loop {
        print!("{}", if buffer.is_empty() { ">>> " } else { "... " });
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        match stdin.lock().read_line(&mut line) {
            Ok(0) => {
                println!();
                return 0; // EOF
            }
            Ok(_) => {}
            Err(err) => {
                eprintln!("error: could not read input: {err}");
                return 1;
            }
        }
        buffer.push_str(&line);
        if !is_complete(&buffer) {
            continue;
        }
        let source = std::mem::take(&mut buffer);
        if source.trim().is_empty() {
            continue;
        }
        if let Err(err) = interpreter.eval_program(&source) {
            eprintln!("error: {err}");
        }
    }
}

fn main() {
    // Large stack: the evaluator recurses per ParsaLang call, and the
    // call-depth limit must error cleanly instead of overflowing the host.
    let handle = std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(real_main)
        .expect("failed to spawn main thread");
    std::process::exit(handle.join().expect("main thread panicked"));
}

fn real_main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(|s| s.as_str()) {
        None => repl(),
        Some("--help") | Some("-h") => {
            println!("{USAGE}");
            0
        }
        Some("--version") | Some("-V") => {
            println!("parsalang {}", env!("CARGO_PKG_VERSION"));
            0
        }
        Some("-e") => match args.get(1) {
            Some(source) => run_source(source),
            None => {
                eprintln!("error: `-e` needs code to run\n\n{USAGE}");
                2
            }
        },
        Some("-") => {
            let mut source = String::new();
            match std::io::stdin().read_to_string(&mut source) {
                Ok(_) => run_source(&source),
                Err(err) => {
                    eprintln!("error: could not read stdin: {err}");
                    1
                }
            }
        }
        Some(path) => match std::fs::read_to_string(path) {
            Ok(source) => run_source(&source),
            Err(err) => {
                eprintln!("error: could not read `{path}`: {err}");
                1
            }
        },
    };
    code
}
