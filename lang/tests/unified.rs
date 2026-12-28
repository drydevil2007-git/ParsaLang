//! M16 frontend unification: one lexer/parser/AST, two engines.
//!
//! These tests prove the same source runs through the tree-walking
//! interpreter and through compile-to-PBC1 + the reference host VM
//! with identical output (for programs in the compiled subset), and
//! that constructs outside the compiled subset fail compilation with
//! a clean, positioned error instead of miscompiling.

use parsalang::{compile, run_bytes, run_source};
use std::fs;
use std::path::PathBuf;

/// Run `src` on both engines; assert identical output; return it.
fn run_both(src: &str) -> String {
    let interpreted =
        run_source(src).unwrap_or_else(|e| panic!("interpreter failed: {e}\nsource:\n{src}"));
    let bytes = compile(src).unwrap_or_else(|e| panic!("compile failed: {e}\nsource:\n{src}"));
    let compiled = run_bytes(&bytes)
        .unwrap_or_else(|e| panic!("vm failed: {e}\nsource:\n{src}"))
        .output;
    assert_eq!(interpreted, compiled, "engines disagree\nsource:\n{src}");
    interpreted
}

fn example(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("examples")
        .join(name);
    fs::read_to_string(path).unwrap()
}

#[test]
fn examples_run_on_both_engines() {
    // Every example except arrays.parsa is in the compiled subset now
    // that the subset includes compound assignment, `for` over ranges,
    // erased int/string annotations, and both comment spellings.
    // In particular counter.parsa (the interpreter counter) compiles,
    // so counter.parsa and counter_pbc.parsa have converged: both run
    // everywhere; counter_pbc.parsa stays as the `#`-comment /
    // function-tick sample the M15 tests reference.
    assert_eq!(
        run_both(&example("counter.parsa")),
        "شمارنده: 1\nشمارنده: 2\nشمارنده: 3\nشمارنده: 4\nشمارنده: 5\nتمام شد!\n"
    );
    assert_eq!(
        run_both(&example("counter_pbc.parsa")),
        "شمارنده: 3\nشمارنده: 6\nشمارنده: 9\nشمارنده: 12\nپایان: 12\n"
    );
    assert_eq!(
        run_both(&example("hello.parsa")),
        "سلام 0!\nسلام 1!\nسلام 2!\nشمارش کامل شد: 3\n\
         ParsaLang on ParsaOS: 42\n6! = 720\nPersian digits: ۱۲۳ - EN/FA mixed OK\n"
    );
    assert_eq!(
        run_both(&example("fizzbuzz.parsa")),
        "1\n2\nFizz\n4\nBuzz\nFizz\n7\n8\nFizz\nBuzz\n11\nFizz\n13\n14\nFizzBuzz\n"
    );
    assert_eq!(
        run_both(&example("fibonacci.parsa")),
        "fib(0) = 0\nfib(1) = 1\nfib(2) = 1\nfib(3) = 2\nfib(4) = 3\n\
         fib(5) = 5\nfib(6) = 8\nfib(7) = 13\nfib(8) = 21\nfib(9) = 34\n"
    );
    assert_eq!(
        run_both(&example("greeting.parsa")),
        "سلام دنیا! به پارسا‌اواس خوش آمدی 🌟\nصبح بخیر!\n"
    );
    // arrays.parsa stays interpreter-only, and says so cleanly.
    let err = compile(&example("arrays.parsa")).unwrap_err().to_string();
    assert!(err.contains("unsupported in compiled subset"), "{err}");
    assert!(err.contains("array literal"), "{err}");
    assert!(err.contains("line 3, column"), "{err}");
}

#[test]
fn logic_short_circuits_on_both_engines() {
    // The right side must not run when the left decides: `boom`
    // would divide by zero (and bump the counter) if evaluated.
    let src = r#"
let calls = 0
fn boom() {
    calls += 1
    return 1 / 0 == 0
}
print(false && boom())
print(true || boom())
print(calls)
print(true && 1 < 2, false || 2 < 1)
print(true and not false, false or true)
"#;
    assert_eq!(run_both(src), "false\ntrue\n0\ntrue false\ntrue true\n");
}

#[test]
fn compound_assignment_and_multi_arg_print() {
    let src = r#"
let x = 10
x += 5
x *= 2
x -= 3
x /= 3
x %= 4
let s = "سلام"
s += " دنیا"
print(x, s, x + 1)
print()
print("تنها")
"#;
    assert_eq!(run_both(src), "1 سلام دنیا 2\n\nتنها\n");
}

#[test]
fn all_comment_spellings_on_both_engines() {
    // `//` and `/* */` were interpreter-only, `#` was compiler-only;
    // the shared lexer accepts all three everywhere.
    let src = "# hash comment\n// slash comment\n/* block\n   comment */\nprint(1) # trailing\nprint(2) // trailing\n";
    assert_eq!(run_both(src), "1\n2\n");
}

#[test]
fn loops_break_continue_and_for_ranges() {
    let src = r#"
let sum = 0
let i = 0
while i < 100 {
    i += 1
    if i % 2 == 0 { continue }
    if i > 9 { break }
    sum += i
}
print(sum)
for j in 1..=3 { print(j) }
for j in 0..3 { print(j) }
for j in 0..10 {
    if j == 2 { continue }
    if j == 4 { break }
    print(j)
}
// Assigning to the loop variable does not affect iteration, and the
// bounds are evaluated once.
let n = 3
for j in 0..n {
    n = 100
    j = 99
    print(j)
}
print(n)
"#;
    assert_eq!(
        run_both(src),
        "25\n1\n2\n3\n0\n1\n2\n0\n1\n3\n99\n99\n99\n100\n"
    );
}

#[test]
fn scoping_shadowing_and_globals() {
    let src = r#"
let x = 1
{
    let x = 2
    print(x)
}
print(x)
fn shadow() {
    let x = 3
    return x
}
fn bump() {
    x += 10
    return x
}
print(shadow(), bump(), x)
"#;
    assert_eq!(run_both(src), "2\n1\n3 11 11\n");
}

#[test]
fn persian_everywhere_on_both_engines() {
    let src = "let شمارنده = ۱۲۳\nlet می‌خواهم = true\n\
               print(\"مقدار: {شمارنده + ۷}\", می‌خواهم)\n\
               print(\"x={\"سلام\"}\")\n";
    assert_eq!(run_both(src), "مقدار: 130 true\nx=سلام\n");
}

#[test]
fn annotations_erased_for_compiled_types() {
    // int/bool/string annotations parse in the shared frontend and
    // are erased by the compiler (the interpreter checks them).
    let src = r#"
let x: int = 5
fn greet(name: string) -> string { return "سلام {name}" }
print(x, greet("دنیا"))
"#;
    assert_eq!(run_both(src), "5 سلام دنیا\n");
}

#[test]
fn unsupported_constructs_error_cleanly_with_position() {
    let cases: &[(&str, &str)] = &[
        ("let a = 1\nlet b = 1.5\n", "float literal"),
        ("let a = [1, 2]\n", "array literal"),
        ("let a = 1\nprint(a[0])\n", "indexing"),
        (
            "fn f() { fn g() { return 1 } return g() }\nprint(f())\n",
            "nested function",
        ),
        ("for c in \"سلام\" { print(c) }\n", "non-range"),
        ("let x\nprint(x)\n", "without an initializer"),
        ("print(nil)\n", "`nil` literal"),
        ("let x: float = 1\n", "`float` type annotation"),
        ("print(len(\"سلام\"))\n", "builtin `len(...)`"),
        ("let x = print(1)\n", "`print(...)` used as an expression"),
        ("fn f() { return 1 }\nlet g = f\n", "used as a value"),
        ("let r = 0..10\n", "range value"),
    ];
    for (src, needle) in cases {
        let err = compile(src).unwrap_err().to_string();
        assert!(
            err.contains("unsupported in compiled subset"),
            "source {src:?} error should name the subset limit: {err}"
        );
        assert!(err.contains(needle), "source {src:?}: {err}");
        assert!(
            err.contains("line ") && err.contains(", column "),
            "source {src:?} error should carry line/column: {err}"
        );
        // The interpreter still runs these programs (or rejects them
        // for its own runtime reasons) — compilation failing must not
        // be a parse failure of the shared frontend.
        assert!(
            !err.contains("parse error") && !err.contains("lex error"),
            "source {src:?} should parse in the shared frontend: {err}"
        );
    }
    // Exact position: the float literal starts at line 2, column 9.
    let err = compile("let a = 1\nlet b = 1.5\n").unwrap_err().to_string();
    assert!(err.contains("line 2, column 9"), "{err}");
}

#[test]
fn break_continue_outside_loop_are_compile_errors() {
    for src in ["break\n", "continue\n", "fn f() { break }\nprint(1)\n"] {
        let err = compile(src).unwrap_err().to_string();
        assert!(err.contains("outside of a loop"), "{src:?}: {err}");
        assert!(err.contains("line "), "{src:?}: {err}");
    }
}

#[test]
fn lone_interpolation_is_a_string_on_both_engines() {
    // M15 kept the interpolated value's type for a lone `"{x}"`;
    // the interpreter always makes a string. Unified: always string.
    assert_eq!(run_both("let s = \"{5}\"\nprint(s + \"!\")\n"), "5!\n");
    assert_eq!(run_both("print(\"{true}\", \"{1 + 2}\")\n"), "true 3\n");
}
