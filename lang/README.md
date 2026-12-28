# ParsaLang (working name) — the ParsaOS app language, prototype

> **Name status:** "ParsaLang" and the `.parsa` file extension are a
> *working name* chosen for this prototype. Diti decides the real name;
> renaming later is a find-and-replace. The OS stays ParsaOS either way.

This is **Milestone 12**: a host-side, tree-walking interpreter in Rust
(`src/lexer.rs` → `src/parser.rs` → `src/interp.rs`, no dependencies) that
pins down the core language from the hybrid decision in
[`DESIGN.md`](DESIGN.md) — simple scripting feel, Rust-like safety
underneath, Persian/RTL first-class — before we invest in a compiler or
the declarative UI layer.

## Run it

```sh
cd lang
cargo run -- examples/counter.parsa     # run a program file
cargo run -- examples/greeting.parsa    # Persian identifiers + digits
cargo run -- -e 'print("سلام", 6 * 7)'  # one-liner
cargo run                               # REPL (multi-line blocks work)
cargo test                              # lexer/parser/evaluator + examples
```

## A taste

```rust
// شمارنده — the DESIGN.md counter, minus the UI layer (for now)
state count = 0
while count < 5 {
    count += 1
    print("شمارنده: {count}")
}

fn fib(n: int) -> int {
    if n < 2 { return n }
    return fib(n - 1) + fib(n - 2)
}
```

More in [`examples/`](examples/): `counter`, `fibonacci`, `greeting`,
`fizzbuzz`, `arrays` — each one's exact output is asserted by the tests.

## What's in the prototype

- **Variables**: `let x = 1`, `state x = 1` (alias for now — it will mean
  reactive UI state), optional `let mut`, reassignment, compound
  assignment (`+= -= *= /= %=`), block scoping with shadowing. Using or
  assigning an undeclared variable is an error.
- **Types**: `int` (i64), `float` (f64), `bool`, `string`, `array`,
  `range`, `function`, `nil`. Annotations are optional
  (`let x: int = 5`, `fn f(a: int) -> int`) and are **checked at runtime**
  in this prototype — the stand-in for the static checker + inference in
  the design. A declared `float` accepts an `int` (coerced); nothing else
  converts implicitly.
- **Operators**: `+ - * / %` (string `+` concatenates; int/int stays int),
  `== != < <= > >=`, `&&`/`and`, `||`/`or` (short-circuit), `!`/`not`,
  unary `-`. Conditions must be `bool` — no truthiness. Integer overflow
  and division by zero are errors, never silent wraps.
- **Control flow**: `if` / `else if` / `else`, `while`, `for x in ...`
  over ranges (`0..10`, `1..=10`), arrays, and strings; `break`,
  `continue`.
- **Functions**: `fn name(params) { ... }`, `return`, recursion,
  closures (a function captures its defining scope; nested `fn` works),
  first-class values. Call depth is capped (512) with a clean error
  instead of a host stack overflow.
- **Strings**: Unicode, escapes (`\n \t \" \\ \{ \}` …), and interpolation
  `"{expr}"` exactly like the DESIGN.md sketch (`"شمارنده: {count}"`).
- **Persian first-class**: Persian string literals, Persian identifiers
  (including ZWNJ, e.g. `می‌خواهم`), Persian/Arabic-Indic digits in
  numeric literals (`۱۲۳` = 123). Keywords are English for now; Persian
  keyword aliases are still TBD in DESIGN.md.
- **Arrays**: literals `[1, 2, 3]`, indexing `a[0]`, index assignment,
  `push`, `len`, `for-in`, element-wise `==`. String indexing returns a
  one-character string; `len` counts characters, not bytes.
- **Builtins**: `print(...)` (space-separated, newline), `len`, `str`,
  `int`, `float`, `type_of`, `push`.
- **Comments**: `//` line and `/* ... */` block. Semicolons optional.
- **Errors**: lex/parse/runtime errors all carry line + column, e.g.
  `error: runtime error at line 1, column 7: undefined variable \`nope\``,
  with hints where they help ("declare it first with `let x = ...`").

## Grammar (EBNF-ish)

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
postfix    = primary { "(" [expr {"," expr}] ")" | "[" expr "]" } ;
primary    = int | float | string | "true" | "false" | "nil" | ident
           | "(" expr ")" | "[" [expr {"," expr}] "]" ;
string     = '"' { char | escape | "{" expr "}" } '"' ;
```

## How this maps to the DESIGN.md hybrid decision

| Design decision | Prototype status |
|---|---|
| Friendly, readable syntax | ✅ braces + optional semicolons, `and`/`or`/`not` aliases |
| Type inference, annotations where they matter | ⚠️ annotations parse and are runtime-checked; inference + static checking are next |
| Declarative UI built in (`app`/`view`/`state`) | ❌ not yet — `state` is a `let` alias; UI layer is a later milestone |
| Static checking, no null, errors as values | ⚠️ no truthiness / no implicit conversion / overflow errors now; `nil` exists in the prototype, errors-as-values not yet |
| Persian strings + RTL first-class | ✅ strings, identifiers, digits, interpolation (RTL rendering is the OS text stack's job, already in the kernel) |
| English keywords, Persian alias TBD | ✅ English; alias still TBD |
| AOT compile to native per architecture | ❌ not yet — tree-walking interpreter on the host |
| Memory-safe, sandboxed capabilities | ⚠️ no pointers in the language; sandboxing arrives with running on ParsaOS |
| One file = one app | ✅ for scripts; packages/modules not yet |

## NOT yet (deliberately)

- Declarative UI (`app`, `view`, `column`, `button`, reactive `state`)
- Static type checking and inference (annotations are runtime-checked)
- AOT compilation / bytecode VM; running on ParsaOS itself (needs the
  userspace + GUI milestones to meet it)
- Modules/imports, packages, structs/records, pattern matching
- Errors as values (`Result`-style), string methods, maps/dictionaries
- Persian keyword aliases, input/file/network builtins (capability-gated
  on the OS, per DESIGN.md non-negotiables)

## Layout

- `src/lexer.rs` — tokenizer (Persian digits/identifiers, interpolation)
- `src/ast.rs` — AST, every node carries line/column
- `src/parser.rs` — recursive-descent parser
- `src/interp.rs` — tree-walking evaluator, scopes, closures, builtins
- `src/main.rs` — CLI: file / `-e` / stdin / REPL
- `src/lib.rs` — `run_source()` embedding API (used by the tests)
- `examples/*.parsa` — runnable examples, outputs asserted in tests
- `tests/integration.rs` — end-to-end language tests

## Next steps (proposed)

1. Decide the real name + extension, and Persian keyword aliases.
2. Static checker pass (types + inference) over the same AST, so
   annotation errors become compile-time.
3. Structs + errors-as-values; modules.
4. Declarative UI syntax (`app`/`view`) parsed to an AST the future GUI
   can render — first on the host, then on ParsaOS userspace.
5. Bytecode VM or AOT backend once the language surface settles.
