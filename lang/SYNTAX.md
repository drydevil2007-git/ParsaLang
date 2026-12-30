# ParsaLang Syntax Reference

ParsaLang is the application programming language of ParsaOS. It is an
**independent, zero-dependency language**: the lexer, parser, interpreter,
bytecode compiler and both VMs in this directory are original ParsaLang code
with no code copied from justOS or any other language/project, and the crate
has no third-party dependencies. It runs standalone on the host
(`cargo run`, `parsac`) and inside ParsaOS (the `parsa` / `run` shell
commands and the in-kernel PBC1 VM).

- File extension: `.parsa` (compiled bytecode: `.pbc`)
- Final name: **ParsaLang** (the earlier "working name" note is retired)
- Persian version of this reference: [`SYNTAX.fa.md`](SYNTAX.fa.md)
- Design rationale and roadmap: [`DESIGN.md`](DESIGN.md), [`README.md`](README.md)

ParsaLang has **one frontend and two engines**:

1. **Interpreter** (`src/interp.rs`) — tree-walking, implements the full
   language described here.
2. **Compiler + PBC1 bytecode VM** (`parsac`, `src/pbc/`) — compiles a
   well-defined subset of the same AST to bytecode that also runs on the
   no_std VM inside ParsaOS. Anything outside the subset is a clean,
   positioned compile error (never silently miscompiled). See
   [§15](#15-interpreter-vs-compiled-pbc1-subset).

---

## 1. Quick reference

```parsa
// Variables
let name = "دنیا"          // immutable-looking binding (all variables are assignable)
let mut count = 0          // `mut` is accepted for familiarity; same semantics
state clicks = 0           // `state` is currently an alias for `let`
let total: int = 5         // optional type annotation

// Functions
fn greet(who: string) -> string {
    return "سلام {who}!"
}

// Control flow
if count < 3 {
    print("small")
} else if count == 3 {
    print("three")
} else {
    print("big")
}

while count < 5 {
    count += 1
}

for i in 0..5 { print(i) }      // 0 1 2 3 4 (exclusive)
for i in 1..=5 { print(i) }     // 1 2 3 4 5 (inclusive)

// Arrays, builtins, strings
let a = [1, 2, 3]
push(a, 4)
print(len(a), a[0], "نمره‌ها: {a}")

// Persian identifiers, Persian digits, ZWNJ
let شمارنده = ۱۲۳
let می‌خواهم = true
print(شمارنده + ۷, می‌خواهم)     // 130 true
```

---

## 2. Running ParsaLang

From `lang/`:

```sh
cargo run -- examples/hello.parsa        # interpreter: run a file
cargo run -- -e 'print("سلام", 6 * 7)'   # one-liner
cargo run -- -                            # read program from stdin
cargo run                                 # REPL (multi-line blocks work)
cargo run --bin parsac -- examples/hello.parsa            # compile -> examples/hello.pbc
cargo run --bin parsac -- examples/hello.parsa --run      # compile + run on reference VM
cargo test                                # all language tests
```

`parsalang <file>` runs the interpreter; `parsac <input.parsa> [-o out.pbc] [--run]`
compiles to `PBC1` bytecode (default output: input path with `.pbc`).
`--version` prints the crate version, `--help` prints usage.

Inside ParsaOS (aarch64 shell): `parsa` runs the embedded sample,
`parsa <file.pbc>` / `run <file.pbc>` run bytecode from ramfs, and
`parsa <file.parsa>` reports that source compilation is host-side only
(use `parsac` on the host to produce `.pbc`).

---

## 3. Lexical structure

### 3.1 Encoding, whitespace, statement separation

- Source is UTF-8. All text (identifiers, strings, comments) may contain
  Persian/Arabic and other Unicode characters.
- Spaces, tabs, `\r`, `\n` separate tokens. Statements are separated by
  newlines or `;`; **semicolons are optional** and multiple `;` are allowed.
- A program is a sequence of statements. Blocks use `{ ... }`.

### 3.2 Comments

```parsa
// line comment (C/Rust style)
# line comment (shell/Python style)
/* block comment
   spans lines */
```

`//` and `#` run to the end of the line. `/* ... */` does not nest; an
unterminated block comment is a lex error.

### 3.3 Identifiers and keywords

An identifier starts with a Unicode alphabetic character or `_`, and
continues with Unicode alphanumeric characters, `_`, or **ZWNJ**
(U+200C, نیم‌فاصله). Identifiers are case-sensitive; `x۲` and `x2` are
different names. Persian identifiers such as `شمارنده`, `نام`, and
`می‌خواهم` are ordinary identifiers.

Keywords are **English only** (Persian keyword aliases are not implemented
yet):

```
let  state  fn  if  else  while  for  in  return  break  continue
true false nil and or not
```

`mut` is not a keyword: after `let`/`state` the parser accepts and skips the
literal identifier `mut` (`let mut x = 1`), so you cannot name a variable
`mut` directly after `let`.

### 3.4 Numeric literals

- **Integers**: decimal digits with optional `_` separators (`1_000_000`).
  ASCII `0-9`, Persian `۰-۹` (U+06F0–U+06F9) and Arabic-Indic `٠-٩`
  (U+0660–U+0669) digits may be mixed (`۱۲۳` = 123). Integer literals are
  `i64`; a literal larger than `i64::MAX` is a lex error.
- **Floats**: a decimal point followed by at least one digit (`1.5`), and
  optional exponent `e`/`E` with optional `+`/`-` and digits (`1e3`,
  `2.5e-2`). `1..10` lexes as `1`, `..`, `10` (a range), not as a float.
- There are no hex (`0x`), binary (`0b`) or octal literals.

### 3.5 String literals and interpolation

Strings are double-quoted, single-line UTF-8 text:

```parsa
"سلام دنیا"
"line1\nline2"
"literal \{braces\} and \"quotes\" and \\ backslash"
"شمارنده: {count}"            // interpolation
"x={"سلام"}"                  // nested string inside interpolation
```

- A raw newline inside a string is an error; use `\n`.
- Escapes: `\n`, `\t`, `\r`, `\0`, `\"`, `\\`, `\{`, `\}`. Any other
  escape (`\x`, `\u`, ...) is a lex error.
- `{ expr }` interpolates any expression. The expression is parsed with
  full expression syntax; nested braces and nested string literals are
  supported. `{}` (empty interpolation) is an error. To write literal
  braces use `\{` and `\}`.
- Interpolation formats values with the same rules as `print` / `str`
  (see [§4](#4-values-and-types)).

---

## 4. Values and types

Dynamically typed at runtime, with optional type annotations checked by
the interpreter when values enter a declaration, parameter or return
value.

| Type | Literals / creation | Display (`print`/`str`) | Equality (`==`) |
|---|---|---|---|
| `int` | `42`, `۱۲۳`, `1_000` | decimal (`42`, `-3`) | numeric value |
| `float` | `1.5`, `1e3` | shortest decimal; integral floats get `.0` (`3.0`) | numeric value |
| `bool` | `true`, `false` | `true` / `false` | value |
| `string` | `"..."` | raw text | content |
| `array` | `[1, 2, 3]`, `[]` | `[1, 2, 3]` | element-wise, recursive |
| `range` | `0..5`, `1..=5` | `0..5` / `1..=5` | start, end and inclusivity |
| `function` | `fn f() {}`, builtins | `<fn f>` / `<builtin print>` | always `false` (not compared) |
| `nil` | `nil`, a `let` without initializer, a function without `return` | `nil` | `nil == nil` is `true` |

Notes:

- `int` and `float` compare and mix numerically: `1 == 1.0` is `true`,
  `1 + 2.5` is `3.5`. `int` arithmetic with two ints stays `int`
  (`7 / 2 == 3`), while mixing an int with a float produces a `float`.
- `int` and `string` never compare equal (`1 == "1"` is `false`).
- `nil` compares equal only to `nil`; comparing other types with `==`
  simply returns `false`.
- Ordering (`<`, `<=`, `>`, `>=`) works on numbers and strings
  (lexicographic by Unicode scalar value); on other types it is a
  runtime error.
- `type_of(x)` returns `"int"`, `"float"`, `"bool"`, `"string"`, `"array"`,
  `"range"`, `"function"` or `"nil"`.

### Type annotations

Optional annotations use these type names:

```
int   float   bool   string   array   nil   any
```

```parsa
let x: int = 5
let ratio: float = 5          // int is coerced to 5.0
fn add(a: int, b: int) -> int {
    return a + b
}
```

- In the interpreter, annotations are checked when the value is bound:
  variable declaration, function argument, and function return value.
  A declared `float` accepts an `int` and coerces it; every other
  annotation requires an exact type match (`any` accepts everything).
  An unknown type name is a parse error.
- Annotations on a `let` are **not** re-checked on later assignment:
  `let x: int = 5; x = "a"` is allowed by the interpreter (static
  checking is future work).
- The compiler accepts `int`, `bool`, `string` and `any` annotations and
  erases them unchecked; `float`, `array` and `nil` annotations are
  rejected in the compiled subset.

---

## 5. Variables and assignment

```parsa
let x = 1                // infer value
let y: int = 2           // annotated
let z                    // no initializer: starts as nil
state count = 0          // alias for `let` (future reactive UI state)
let mut total = 0        // `mut` accepted; all variables are assignable

x = x + 1                // assignment
x += 1; x -= 1; x *= 2   // compound assignment: += -= *= /= %=
x /= 2; x %= 3
```

- Every variable is mutable; `mut` is accepted only for familiarity.
- Assignment (`x = ...`) requires an existing variable; assigning to an
  undeclared name is a runtime error (interpreter) or compile error
  (compiler: undefined variable).
- Compound assignment targets a plain variable only (`a[0] += 1` is a
  parse error: compound assignment target must be a variable). Use
  `a[0] = a[0] + 1` instead.
- `arr[i] = expr` assigns an array element (index must be `int` in
  bounds; arrays are reference values shared between variables).
- Blocks (`{ ... }`, `if`, `while`, `for` bodies) create a child scope;
  `let` inside a block shadows outer names and disappears at block end.
  The interpreter allows re-declaring a name in the same scope (the new
  binding replaces the old); the compiler rejects duplicate top-level
  globals (locals may shadow in nested blocks, and duplicate locals in
  the same function scope are accepted with last-one-wins slot reuse).
- Assignment is a statement, not an expression.

---

## 6. Operators and precedence

From lowest to highest precedence:

| Level | Operators | Associativity | Notes |
|---|---|---|---|
| 1 | `or`, `\|\|` | left | short-circuit, operands must be `bool` (interpreter) |
| 2 | `and`, `&&` | left | short-circuit, operands must be `bool` (interpreter) |
| 3 | `==`, `!=` | left | any values; returns `bool` |
| 4 | `<`, `<=`, `>`, `>=` | left | numbers or strings |
| 5 | `..`, `..=` | non-associative | range construction, int bounds only |
| 6 | `+`, `-` | left | int/float arithmetic; `+` also concatenates two strings |
| 7 | `*`, `/`, `%` | left | arithmetic |
| 8 | unary `-`, `!`, `not` | prefix (right) | `-` on int/float; `!`/`not` on bool |
| 9 | call `f(...)`, index `a[i]` | postfix, left-to-right chaining | |

Semantics:

- **Integer arithmetic** uses `i64`. Overflow (including `-i64::MIN`) and
  division/modulo by zero are runtime errors in the interpreter; the
  bytecode VM wraps on overflow and errors on division by zero.
  `/` on ints truncates toward zero (`-17 / 5 == -3`, `17 % 5 == 2`).
- **Float arithmetic** follows IEEE-754; division or modulo by `0.0` is
  a runtime error (not infinity).
- **`+`** on two strings concatenates; string `+` anything else is a
  type mismatch. Arrays do not support `+`.
- **`&&`/`and`, `||`/`or`** short-circuit: the right side is not
  evaluated when the left side decides the result (`false && nope` is
  `false`). The interpreter requires `bool` operands; the compiled VM
  uses truthiness (see [§15](#15-interpreter-vs-compiled-pbc1-subset)).
- **Unary `!`/`not`** requires a `bool` in the interpreter.
- **Range** `a..b` is exclusive of `b`; `a..=b` includes `b`. Bounds must
  be `int`. A range is a first-class value (`let r = 0..3`, `len(r)`,
  `for i in r`, `print(r)`); if `start > end` the range is empty.
- There is no `**` power operator, no bitwise operators, no `?:`
  conditional expression, and no `++`/`--`.

---

## 7. Control flow

```parsa
if score >= 18 {
    print("عالی")
} else if score >= 10 {
    print("قبول")
} else {
    print("مردود")
}

while count < 5 {
    count += 1
    if count == 2 { continue }
    if count == 4 { break }
}

for i in 0..10 { print(i) }       // 0..9
for i in 1..=3 { print(i) }       // 1 2 3
for v in [10, 20] { print(v) }    // arrays
for c in "سلام" { print(c) }      // one-character strings

{
    let scoped = 1                // bare block
}
```

- Conditions (`if`, `while`) must be `bool` in the interpreter — there is
  no truthiness (`if 1 { ... }` is a runtime error). The compiled VM
  accepts truthiness.
- `else if` is sugar for an `else` block containing another `if`.
- `for x in iterable` accepts an **array** (snapshotted before the loop,
  so pushing inside the body does not extend it), a **range**, or a
  **string** (iterates Unicode characters). Iterating anything else is a
  runtime error.
- The loop variable is a fresh binding per iteration; assigning to it
  inside the body does not change the iteration sequence.
- `break` and `continue` work in `while` and `for`; outside a loop they
  are runtime errors (interpreter) or compile errors (compiler).
- Blocks create a new scope; assignments inside blocks update the
  nearest existing binding (`x = 3` inside an `if` updates outer `x`).

---

## 8. Functions and closures

```parsa
fn fact(n: int) -> int {
    if n <= 1 { return 1 }
    return n * fact(n - 1)
}

fn greet(name) {                 // no annotation, no return type
    print("سلام {name}!")
}

fn make_adder(x) {
    fn add(y) { return x + y }   // nested function captures x
    return add
}
let add5 = make_adder(5)
print(add5(37))                  // 42

fn no_return() { let x = 1 }
print(no_return())               // nil (interpreter) / 0 (compiled)
```

- Functions are first-class values and **closures**: a function captures
  its defining environment, and nested `fn` declarations can mutate
  captured variables (as in the `make_counter` example).
- `return expr` returns a value; bare `return` returns `nil`. Falling off
  the end returns `nil` in the interpreter (the compiled VM returns `0`).
- Calls check argument count at runtime (interpreter) or compile time
  (compiler) and type-check annotated parameters and return values.
- Call depth is capped at **512** in the interpreter, producing a clean
  error instead of a host stack overflow.
- Interpreter: functions are defined in source order (calling before the
  declaration is an undefined-variable error). Compiler: top-level `fn`s
  are hoisted and callable from anywhere.
- Builtins (`print`, `len`, ...) are ordinary callable values too
  (`let f = print; f("hi")` works in the interpreter).
- `fn main` and (in the compiled subset) `fn print` are reserved names.

---

## 9. Arrays

```parsa
let scores = [18, 20, 15, 19]     // array literal; [] is empty; trailing comma OK
push(scores, 17)                  // append in place, returns nil
print(scores[0], scores[2])       // index from 0; out of bounds is an error
scores[1] = 99                    // index assignment (no negative indexes)
print(len(scores))                // 5
print(scores)                     // [18, 99, 15, 19, 17]
for s in scores { print(s) }
print([1, 2] == [1, 2])           // true (element-wise)
```

- Arrays are mutable reference values: `let b = a` shares the same array
  (`push(b, 1)` is visible through `a`).
- Indexing requires an `int`; out-of-bounds and negative indexes are
  runtime errors. There is no slicing syntax.
- Arrays can hold values of mixed types (`[1, "two", true]`).
- `push` mutates the array and returns `nil`; `len` returns the element
  count.
- Arrays are interpreter-only in the compiled subset (see §15).

---

## 10. Strings

- Strings are Unicode text; `len("سلام")` is **4** (characters, not
  bytes).
- `s[i]` returns the i-th character as a one-character string;
  out-of-bounds and negative indexes are errors.
- `"a" + "b"` concatenates; `==`, `!=`, `<`, `<=`, `>`, `>=` compare by
  Unicode scalar values.
- `{expr}` interpolation converts any value with its display form;
  nested interpolation and nested strings work:
  `"x={"سلام"} y={1 + 2}"` → `x=سلام y=3`.
- Escapes and literal braces are listed in §3.5.
- Strings are immutable; there are no string methods (`s.split`, ...)
  yet — use `len`, indexing, `+`, and `for c in s`.

---

## 11. Builtins

| Builtin | Arity | Behavior |
|---|---|---|
| `print(...)` | 0+ | Writes arguments space-separated plus `\n`; zero args prints an empty line. Returns `nil`. In the compiled subset only `print(...)` as a statement is supported. |
| `len(x)` | 1 | Character count for strings, element count for arrays, number of values for a range (`len(1..=5) == 5`, `len(1..5) == 4`; reversed range is `0`). Other types: runtime error. |
| `str(x)` | 1 | Display form as a string (same text `print` writes). |
| `int(x)` | 1 | `int` unchanged; `float` truncated toward zero; `bool` → `0`/`1`; string parsed as decimal after trimming whitespace (failure is a runtime error). |
| `float(x)` | 1 | `int` → `float`; `float` unchanged; string parsed after trimming whitespace (failure is a runtime error). `bool` is not accepted. |
| `type_of(x)` | 1 | Type name string: `int`, `float`, `bool`, `string`, `array`, `range`, `function`, `nil`. |
| `push(arr, value)` | 2 | Appends `value` to `arr` in place and returns `nil`; non-array first argument is a runtime error. |

All builtins are only in the interpreter; the PBC1 compiler supports
`print(...)` statements and rejects the others with a positioned error.

---

## 12. Errors

Every error carries a 1-based line and column and the phase name:

```
lex error at line 1, column 9: unexpected character `^`
parse error at line 2, column 2: compound assignment target must be a variable
runtime error at line 1, column 11: division by zero
```

Common runtime errors: undefined variable, type mismatch (`1 + "a"`,
`if 1 { ... }`), division by zero, integer overflow, index out of bounds,
wrong argument count, call depth exceeded, `break`/`continue` outside a
loop, `return` outside a function.

Compiler errors look like
`line 3, column 14: unsupported in compiled subset: ...` or
`line 2, column 1: duplicate global variable 'x'`, and VM errors like
`vm: instruction budget exceeded`.

---

## 13. Persian-first features

- Persian/Arabic string literals, identifiers (including ZWNJ), and
  comments.
- Persian (`۰-۹`) and Arabic-Indic (`٠-٩`) digits in numeric literals,
  including floats/exponents (`۳.۵`, `۱e۳`).
- Interpolation works with Persian identifiers and digits:
  `"شمارنده: {count}"`.
- Rendering shaped RTL text is the OS text stack's job; the host CLI
  prints UTF-8 directly, so output is correct in any UTF-8 terminal.

---

## 14. Grammar (EBNF-ish)

This is the shared syntax parsed by both engines (`src/parser.rs`):

```ebnf
program    = { statement } ;
statement  = let_stmt | fn_decl | if_stmt | while_stmt | for_stmt
           | return_stmt | "break" | "continue" | block
           | assignment | expr_stmt ;
let_stmt   = ("let" | "state") ["mut"] ident [":" type] ["=" expr] ;
fn_decl    = "fn" ident "(" [param {"," param}] ")" ["->" type] block ;
param      = ident [":" type] ;
type       = "int" | "float" | "bool" | "string" | "array" | "nil" | "any" ;
if_stmt    = "if" expr block ["else" (if_stmt | block)] ;
while_stmt = "while" expr block ;
for_stmt   = "for" ident "in" expr block ;
return_stmt= "return" [expr] ;
assignment = ident ("=" | "+=" | "-=" | "*=" | "/=" | "%=") expr
           | expr "[" expr "]" "=" expr ;
block      = "{" { statement } "}" ;

expr       = or_expr ;
or_expr    = and_expr { ("||" | "or") and_expr } ;
and_expr   = equality { ("&&" | "and") equality } ;
equality   = comparison { ("==" | "!=") comparison } ;
comparison = range { ("<" | "<=" | ">" | ">=") range } ;
range      = additive [(".." | "..=") additive] ;
additive   = multiplicative { ("+" | "-") multiplicative } ;
multiplicative = unary { ("*" | "/" | "%") unary } ;
unary      = ("-" | "!" | "not") unary | postfix ;
postfix    = primary { "(" [expr {"," expr} [","]] ")"
                     | "[" expr "]" } ;
primary    = int | float | string | "true" | "false" | "nil" | ident
           | "(" expr ")" | "[" [expr {"," expr} [","]] "]" ;
string     = '"' { char | escape | "{" expr "}" } '"' ;
comment    = "//" { char } | "#" { char } | "/*" { char } "*/" ;
```

`ident` includes Unicode letters/digits, `_` and ZWNJ; `int` accepts
ASCII/Persian/Arabic-Indic digits and `_` separators; `float` additionally
has a fraction and/or exponent. Trailing commas are allowed in parameter,
argument and array lists. Semicolons between statements are optional.

---

## 15. Interpreter vs compiled PBC1 subset

`parsac` compiles the shared AST to the `PBC1` bytecode format
(`src/pbc/bytecode.rs`): header `PBC1`, version 1, entry function index,
function count, global count, string table, then functions with locals
and code. Instructions are one opcode byte plus fixed little-endian
operands (`OP_PUSH_INT`, `OP_PUSH_STR`, `OP_PUSH_BOOL`, locals/globals
load/store, arithmetic/comparison/logical ops, jumps, calls, return,
print, string concat, pop). The same bytecode runs on the host reference
VM (`src/pbc/vm.rs`) and the no_std kernel VM
(`kernel/arch/aarch64/src/vm.rs`, shell `parsa`).

### Supported by the compiler

- `let`/`state` **with an initializer** (top-level = globals, inside
  functions/blocks = locals), optional `mut`, block scoping/shadowing
- top-level `fn` with recursion, `return`; functions are hoisted
- `if`/`else if`/`else`, `while`, `for x in a..b` / `a..=b` over a
  range, `break`, `continue`, bare blocks
- `print(...)` as a statement with any number of arguments
- int/bool/string values; `+ - * / %`, comparisons, `&&`/`||`/`and`/`or`
  (short-circuit), unary `-`/`!`/`not`, string concatenation, `{expr}`
  interpolation
- `int`/`bool`/`string`/`any` annotations (accepted and erased)

### Not compiled (clean positioned error; interpreter-only for now)

- floats; `nil` literals; arrays, array/string indexing and index
  assignment; `for` over arrays/strings; ranges as first-class values
  (`let r = 0..3`, `len(1..=5)`)
- closures, nested `fn`, first-class functions (using a function as a
  value, calling a variable)
- builtins other than statement `print` (`len`, `str`, `int`, `float`,
  `type_of`, `push`), and `print(...)` used as an expression
- variables without an initializer; `float`/`array`/`nil` annotations
- duplicate top-level `let`/`fn` names, a `fn` sharing a global's name,
  `fn main` / `fn print`, `break`/`continue` outside a loop, undefined
  variables/functions, wrong argument counts (resolved at compile time)

### Semantic differences to know

| Behavior | Interpreter | Compiled VM |
|---|---|---|
| `if`/`while`/`&&`/`||`/`!` operands | must be `bool` | truthiness (`0`, `""`, `false` are false) |
| integer overflow | runtime error | wraps (`i64`) |
| function with no `return` / falling off end | `nil` | `0` |
| `return` at top level | runtime error | ends the compiled program |
| type annotations | checked at runtime | erased, not checked |
| string ordering (`"a" < "b"`) | supported | VM type error |
| variable use before declaration | runtime error | hoisted globals start as `0`; functions hoisted |

### VM limits (both host reference VM and kernel VM)

- operand stack: 256 values
- instruction budget: 1,000,000 steps
- output: 64 KiB maximum
- bytecode reads are bounds-checked; there are no raw-pointer or memory
  opcodes. The kernel VM validates locals/globals/string/function indices.

---

## 16. Examples in `lang/examples/`

| File | Shows |
|---|---|
| `hello.parsa` | functions, recursion, interpolation, Persian strings/digits — runs on both engines and inside ParsaOS (`hello.pbc`) |
| `counter.parsa` | `state`, `while`, compound assignment, interpolation (interpreter) |
| `counter_pbc.parsa` | `state`, `#` comments, function mutating a global, while — compiled and interpreted with identical output |
| `fibonacci.parsa` | recursion, optional type annotations, exclusive range loop |
| `fizzbuzz.parsa` | inclusive range, modulo, `else if` chains |
| `greeting.parsa` | Persian function/variable names, Persian digits, ZWNJ, `if`/`else if` |
| `arrays.parsa` | arrays, `push`, `len`, `for-in`, float division, closures |

Run any example with `cargo run -- examples/<name>.parsa` (interpreter)
and `cargo run --bin parsac -- examples/<name>.parsa --run` (compiler +
VM; only the compiled subset, so `arrays.parsa` is interpreter-only).

---

## 17. Not in the language yet

These are honest current limits, not syntax you can use today:

- Static type checking/inference (annotations are runtime-checked in the
  interpreter and erased in the compiler)
- Declarative UI (`app`, `view`, `column`, `button`, reactive `state`) —
  `state` is a `let` alias for now
- Modules/imports, structs/records, maps, pattern matching, enums,
  `Result`/errors-as-values, string methods
- Native AOT compilation (the compiler targets PBC1 bytecode + VMs)
- Inline assembly (`asm`) — design note in `README.md` / `DESIGN.md` only
- Persian keyword aliases
- Input/file/network builtins (capability-gated OS builtins are future
  work; apps run through the shell/OS today)
