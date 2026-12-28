use parsalang::{compile, run_bytes};
use std::fs;
use std::path::PathBuf;

fn run(src: &str) -> String {
    let bytes = compile(src).unwrap_or_else(|e| panic!("compile failed: {}", e));
    run_bytes(&bytes).unwrap_or_else(|e| panic!("vm failed: {}", e)).output
}

fn example(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("examples").join(name)
}

#[test]
fn hello_example_output() {
    let src = fs::read_to_string(example("hello.parsa")).unwrap();
    let out = run(&src);
    let expected = "\
سلام 0!
سلام 1!
سلام 2!
شمارش کامل شد: 3
ParsaLang on ParsaOS: 42
6! = 720
Persian digits: ۱۲۳ - EN/FA mixed OK
";
    assert_eq!(out, expected);
}

#[test]
fn checked_in_bytecode_is_up_to_date() {
    let src = fs::read_to_string(example("hello.parsa")).unwrap();
    let fresh = compile(&src).unwrap();
    let committed = fs::read(example("hello.pbc")).expect("examples/hello.pbc must exist");
    assert_eq!(fresh, committed, "examples/hello.pbc is stale: run `cargo run --bin parsac -- examples/hello.parsa`");
}

#[test]
fn counter_example_uses_state_and_while() {
    let src = fs::read_to_string(example("counter_pbc.parsa")).unwrap();
    let out = run(&src);
    assert_eq!(out, "شمارنده: 3\nشمارنده: 6\nشمارنده: 9\nشمارنده: 12\nپایان: 12\n");
}

#[test]
fn arithmetic_and_precedence() {
    let out = run("print(2 + 3 * 4)\nprint((2 + 3) * 4)\nprint(-7 + 10)\nprint(17 % 5)\nprint(9 / 2)\n");
    assert_eq!(out, "14\n20\n3\n2\n4\n");
}

#[test]
fn booleans_comparisons_if_else() {
    // M16 unification: `&&`/`||` (and `and`/`or`/`not`) are part of
    // the compiled subset now, with short-circuit evaluation. This
    // test previously asserted `&&` was rejected by the compiler.
    let src = r#"
let x = 5
if x > 3 && false { print("no") }
if x > 3 && x < 10 { print("both") }
if x < 3 || x == 5 { print("either") }
print(true and not false, false or true)
"#;
    assert_eq!(run(src), "both\neither\ntrue true\n");
    let out = run("let x = 5\nif x > 3 { print(\"big\") } else { print(\"small\") }\nif x != 5 { print(\"ne\") } else { print(\"eq\") }\nif !(x <= 5) { print(\"bad\") } else { print(\"le\") }\n");
    assert_eq!(out, "big\neq\nle\n");
}

#[test]
fn functions_recursion_return_values() {
    let src = r#"
fn add(a, b) { return a + b }
fn fib(n) {
    if n < 2 { return n }
    return fib(n - 1) + fib(n - 2)
}
print(add(2, 3))
print(fib(10))
"#;
    assert_eq!(run(src), "5\n55\n");
}

#[test]
fn globals_and_local_shadowing() {
    let src = r#"
let g = 10
fn bump() {
    g = g + 1
    let local = 100
    return local + g
}
print(bump())
print(g)
print(bump())
print(g)
"#;
    assert_eq!(run(src), "111\n11\n112\n12\n");
}

#[test]
fn persian_identifiers_digits_and_interpolation() {
    let src = r#"
let شمارنده = ۲
print("مقدار: {شمارنده}")
print("دو برابر: {شمارنده * 2}")
print("متن خام {ok}")
"#;
    // `ok` is undefined -> compile error; check identifiers separately.
    assert!(compile(src).is_err());
    let src = "let شمارنده = ۲\nprint(\"مقدار: {شمارنده}\")\nprint(\"دو برابر: {شمارنده * 2}\")\n";
    assert_eq!(run(src), "مقدار: 2\nدو برابر: 4\n");
}

#[test]
fn escapes_and_literal_braces() {
    let src = r#"print("line1\nline2\tTab")
print("literal \{brace\} and \"quote\"")
print("escaped \\ backslash")
"#;
    assert_eq!(run(src), "line1\nline2\tTab\nliteral {brace} and \"quote\"\nescaped \\ backslash\n");
}

#[test]
fn string_concatenation_and_interpolation_chain() {
    let src = r#"
let name = "Parsa"
print("سلام " + name + "!")
print("a{1}b{2}c{1 + 2}")
"#;
    assert_eq!(run(src), "سلام Parsa!\na1b2c3\n");
}

#[test]
fn runtime_errors_are_reported() {
    let bytes = compile("print(1 / 0)\n").unwrap();
    let err = run_bytes(&bytes).unwrap_err();
    assert!(err.contains("division by zero"), "{}", err);
}

#[test]
fn compile_errors_are_reported() {
    assert!(compile("print(missing)\n").unwrap_err().to_string().contains("undefined variable"));
    assert!(compile("fn f(a) { return a }\nprint(f(1, 2))\n").unwrap_err().to_string().contains("expects 1 arguments"));
    assert!(compile("print(1 +)\n").is_err());
    assert!(compile("fn main() { }").is_err()); // reserved name
    assert!(compile("let a = 1\nlet a = 2\n").is_err()); // duplicate global
}

#[test]
fn bytecode_is_deterministic() {
    let src = fs::read_to_string(example("hello.parsa")).unwrap();
    let a = compile(&src).unwrap();
    let b = compile(&src).unwrap();
    assert_eq!(a, b);
    assert_eq!(&a[0..4], b"PBC1");
}
