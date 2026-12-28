//! End-to-end tests: source in, printed output (or error) out.

use parsalang::run_source;

fn run(src: &str) -> String {
    run_source(src).unwrap_or_else(|e| panic!("program failed: {e}\nsource:\n{src}"))
}

fn run_err(src: &str) -> String {
    match run_source(src) {
        Ok(out) => panic!("expected an error, got output: {out:?}\nsource:\n{src}"),
        Err(e) => e.to_string(),
    }
}

#[test]
fn arithmetic_and_precedence() {
    assert_eq!(run("print(2 + 3 * 4)"), "14\n");
    assert_eq!(run("print((2 + 3) * 4)"), "20\n");
    assert_eq!(run("print(17 / 5, 17 % 5, -17 / 5)"), "3 2 -3\n");
    assert_eq!(run("print(1.5 + 1, 7.0 / 2)"), "2.5 3.5\n");
    assert_eq!(run("print(1_000_000 + 1)"), "1000001\n");
}

#[test]
fn variables_and_compound_assignment() {
    let out = run("let x = 10\nx += 5\nx *= 2\nx -= 3\nprint(x)");
    assert_eq!(out, "27\n");
    // Semicolons are optional but allowed.
    assert_eq!(run("let x = 1; x = x + 1; print(x);"), "2\n");
    // `state` is an alias for `let` in the prototype.
    assert_eq!(run("state count = 0\ncount += 1\nprint(count)"), "1\n");
    // Declared without a value starts as nil.
    assert_eq!(run("let x\nprint(x, type_of(x))"), "nil nil\n");
}

#[test]
fn comparisons_and_booleans() {
    assert_eq!(
        run("print(1 < 2, 2 <= 2, 3 > 4, 3 >= 4)"),
        "true true false false\n"
    );
    assert_eq!(
        run("print(1 == 1.0, 1 != 2, \"a\" == \"a\")"),
        "true true true\n"
    );
    assert_eq!(
        run("print(true && false, true || false, !true)"),
        "false true false\n"
    );
    assert_eq!(
        run("print(true and not false, false or true)"),
        "true true\n"
    );
    // Short-circuit: the undefined variable must not be evaluated.
    assert_eq!(run("print(false && nope, true || nope)"), "false true\n");
}

#[test]
fn if_else_chains() {
    let src = r#"
        fn grade(score) {
            if score >= 18 {
                return "عالی"
            } else if score >= 10 {
                return "قبول"
            } else {
                return "مردود"
            }
        }
        print(grade(20), grade(12), grade(5))
    "#;
    assert_eq!(run(src), "عالی قبول مردود\n");
}

#[test]
fn while_for_break_continue() {
    let src = r#"
        let sum = 0
        let i = 0
        while i < 100 {
            i += 1
            if i % 2 == 0 {
                continue
            }
            if i > 9 {
                break
            }
            sum += i
        }
        print(sum)
        for j in 1..=3 {
            print(j)
        }
        for j in 0..3 {
            print(j)
        }
    "#;
    assert_eq!(run(src), "25\n1\n2\n3\n0\n1\n2\n");
}

#[test]
fn functions_recursion_and_closures() {
    let src = r#"
        fn fact(n) {
            if n <= 1 { return 1 }
            return n * fact(n - 1)
        }
        print(fact(10))

        fn make_adder(x) {
            fn add(y) { return x + y }
            return add
        }
        let add5 = make_adder(5)
        print(add5(37))

        fn no_return() { let x = 1 }
        print(no_return())
    "#;
    assert_eq!(run(src), "3628800\n42\nnil\n");
}

#[test]
fn block_scoping_and_shadowing() {
    let src = r#"
        let x = 1
        {
            let x = 2
            print(x)
        }
        print(x)
        if true {
            x = 3
        }
        print(x)
    "#;
    assert_eq!(run(src), "2\n1\n3\n");
}

#[test]
fn strings_interpolation_and_persian() {
    assert_eq!(run(r#"print("سلام {1 + 2} دنیا")"#), "سلام 3 دنیا\n");
    assert_eq!(
        run(r#"let نام = "پارسا"
print("نام: {نام}")"#),
        "نام: پارسا\n"
    );
    // Escapes and literal braces.
    assert_eq!(run(r#"print("a\tb \{c\}")"#), "a\tb {c}\n");
    // Concatenation and comparison.
    assert_eq!(
        run(r#"print("سلام " + "دنیا", "abc" < "abd")"#),
        "سلام دنیا true\n"
    );
    // len counts characters, not bytes.
    assert_eq!(run(r#"print(len("سلام"), "سلام"[0])"#), "4 س\n");
    // Nested interpolation with a string inside.
    assert_eq!(run(r#"print("x={str(42)}")"#), "x=42\n");
}

#[test]
fn persian_digits_and_identifiers() {
    assert_eq!(run("let شمارنده = ۱۲۳\nprint(شمارنده + ۷)"), "130\n");
    assert_eq!(run("let می‌خواهم = true\nprint(می‌خواهم)"), "true\n");
}

#[test]
fn arrays() {
    let src = r#"
        let a = [10, 20, 30]
        print(a[0], a[2], len(a))
        a[1] = 99
        push(a, 40)
        print(a)
        let total = 0
        for v in a { total += v }
        print(total)
        print([1, 2] == [1, 2], [1, 2] == [1, 3])
    "#;
    assert_eq!(run(src), "10 30 3\n[10, 99, 30, 40]\n179\ntrue false\n");
}

#[test]
fn builtins() {
    assert_eq!(
        run(r#"print(str(42), int("17") + 1, float(3), type_of(1), type_of("s"), type_of([1]))"#),
        "42 18 3.0 int string array\n"
    );
    assert_eq!(run("print(len(1..=5), len(1..5))"), "5 4\n");
    // print with no arguments prints an empty line.
    assert_eq!(run("print()"), "\n");
}

#[test]
fn comments() {
    let src = "// line comment\n/* block\n   comment */\nprint(1) // trailing";
    assert_eq!(run(src), "1\n");
    // `#` comments (formerly compiler-frontend only) work here too
    // since the M16 frontend unification.
    assert_eq!(run("# hash comment\nprint(2) # trailing"), "2\n");
}

#[test]
fn type_annotations_checked() {
    assert_eq!(run("let x: int = 5\nprint(x)"), "5\n");
    // int coerces to float where float is declared.
    assert_eq!(run("let x: float = 5\nprint(x)"), "5.0\n");
    let err = run_err("let x: int = \"سلام\"");
    assert!(err.contains("type mismatch"), "{err}");
    assert!(err.contains("line 1"), "{err}");
    let err = run_err("fn f(a: int) -> int { return a }\nprint(f(\"x\"))");
    assert!(err.contains("type mismatch"), "{err}");
    let err = run_err("fn f() -> int { return \"x\" }\nprint(f())");
    assert!(err.contains("type mismatch"), "{err}");
    let err = run_err("let x: banana = 1");
    assert!(err.contains("unknown type"), "{err}");
}

#[test]
fn runtime_errors_have_line_numbers() {
    let err = run_err("let x = 1\nprint(y)");
    assert!(err.contains("undefined variable `y`"), "{err}");
    assert!(err.contains("line 2"), "{err}");

    let err = run_err("x = 5");
    assert!(err.contains("undefined variable `x`"), "{err}");

    let err = run_err("print(1 + \"a\")");
    assert!(err.contains("type mismatch"), "{err}");

    let err = run_err("print(1 / 0)");
    assert!(err.contains("division by zero"), "{err}");

    let err = run_err("if 1 { print(1) }");
    assert!(err.contains("must be bool"), "{err}");

    let err = run_err("let a = [1]\nprint(a[5])");
    assert!(err.contains("out of bounds"), "{err}");

    let err = run_err("fn f(a) { return a }\nprint(f(1, 2))");
    assert!(err.contains("expects 1 argument"), "{err}");

    let err = run_err("break");
    assert!(err.contains("outside of a loop"), "{err}");

    let err = run_err("return 1");
    assert!(err.contains("outside of a function"), "{err}");

    let err = run_err("let x = 9223372036854775807\nprint(x + 1)");
    assert!(err.contains("overflow"), "{err}");
}

#[test]
fn parse_and_lex_errors_have_line_numbers() {
    let err = run_err("let a = 1\nlet b = * 2");
    assert!(err.contains("parse error"), "{err}");
    assert!(err.contains("line 2"), "{err}");

    let err = run_err("print(\"unterminated)");
    assert!(err.contains("unterminated string"), "{err}");

    let err = run_err("let x = 1 @ 2");
    assert!(err.contains("unexpected character"), "{err}");

    let err = run_err("if true {\nprint(1)");
    assert!(err.contains("expected `}`"), "{err}");
}

#[test]
fn infinite_recursion_is_an_error_not_a_crash() {
    let err = run_err("fn f() { return f() }\nf()");
    assert!(err.contains("call depth"), "{err}");
}

#[test]
fn examples_produce_expected_output() {
    assert_eq!(
        run(include_str!("../examples/counter.parsa")),
        "شمارنده: 1\nشمارنده: 2\nشمارنده: 3\nشمارنده: 4\nشمارنده: 5\nتمام شد!\n"
    );
    assert_eq!(
        run(include_str!("../examples/fibonacci.parsa")),
        "fib(0) = 0\nfib(1) = 1\nfib(2) = 1\nfib(3) = 2\nfib(4) = 3\n\
         fib(5) = 5\nfib(6) = 8\nfib(7) = 13\nfib(8) = 21\nfib(9) = 34\n"
    );
    assert_eq!(
        run(include_str!("../examples/greeting.parsa")),
        "سلام دنیا! به پارسا‌اواس خوش آمدی 🌟\nصبح بخیر!\n"
    );
    assert_eq!(
        run(include_str!("../examples/fizzbuzz.parsa")),
        "1\n2\nFizz\n4\nBuzz\nFizz\n7\n8\nFizz\nBuzz\n11\nFizz\n13\n14\nFizzBuzz\n"
    );
    assert_eq!(
        run(include_str!("../examples/arrays.parsa")),
        "نمره‌ها: [18, 20, 15, 19, 17]\nمجموع: 89، میانگین: 17.8\n1 2 3\n"
    );
}
