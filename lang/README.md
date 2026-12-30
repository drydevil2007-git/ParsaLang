# ParsaLang — the independent ParsaOS app language

> **Name:** ParsaLang, file extension `.parsa` (compiled bytecode `.pbc`).
> ParsaLang is an **independent, zero-dependency language**: its lexer,
> parser, interpreter, PBC1 compiler and both VMs in this directory are
> original ParsaLang code — no code is copied from justOS or any other
> project, and the crate has no third-party dependencies. The OS stays
> ParsaOS; the language stands on its own.
>
> Complete syntax reference: [`SYNTAX.md`](SYNTAX.md) (English) and
> [`SYNTAX.fa.md`](SYNTAX.fa.md) (فارسی).

**One frontend, two engines** (no dependencies). Since the M16
unification there is exactly one lexer/parser/AST
(`src/lexer.rs` → `src/parser.rs` → `src/ast.rs`); both engines
consume the same tree:

- **Interpreter** (M12) — host-side, tree-walking (`src/interp.rs`),
  evaluates the full language below. This README's grammar/feature
  sections describe it.
- **Compiler + bytecode VM** (M15, unified frontend M16) — `parsac`
  (`src/pbc/compiler.rs`) compiles the subset of the same AST that
  the `PBC1` bytecode VM executes, plus a reference host VM
  (`src/pbc/vm.rs`); the same bytecode runs inside ParsaOS on the
  no_std VM in `kernel/arch/aarch64/src/vm.rs` (shell command
  `parsa`). Constructs outside the compiled subset are rejected with
  a positioned error naming the construct — never silently
  miscompiled. See "Compiler + bytecode VM" below for the exact
  subset and its limits.

The M15 compiler originally had its own smaller lexer/parser; that
duplication is deleted. Syntax that used to work on only one side
now works on both: `//`, `/* ... */`, and `#` comments; compound
assignment; multi-argument `print`; `&&`/`||`; `for` over ranges;
`break`/`continue`; `int`/`bool`/`string` annotations (erased by the
compiler). `examples/counter.parsa` (the old interpreter counter)
and `examples/counter_pbc.parsa` (its old compiled-subset
counterpart) have converged — both run on both engines;
`counter_pbc.parsa` stays as the `#`-comment/function sample. Every
example except `arrays.parsa` runs on both engines with identical
output, asserted by `tests/unified.rs`.

## Run it

```sh
cd lang
cargo run -- examples/counter.parsa     # interpreter: run a program file
cargo run -- examples/greeting.parsa    # Persian identifiers + digits
cargo run -- examples/hello.parsa       # interpreter runs the kernel sample too
cargo run -- -e 'print("سلام", 6 * 7)'  # one-liner
cargo run                               # REPL (multi-line blocks work)
cargo run --bin parsac -- examples/hello.parsa --run    # compile to PBC1 + run on host VM
cargo run --bin parsac -- examples/counter.parsa --run  # same source, compiled
cargo test                              # interpreter + compiler/VM + unified-engine tests
```

`parsac <input.parsa> [-o output.pbc] [--run]`; without `-o` the
output is the input path with `.pbc` instead of `.parsa`.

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

More in [`examples/`](examples/): `counter`, `counter_pbc`, `hello`,
`fibonacci`, `greeting`, `fizzbuzz`, `arrays` — each one's exact
output is asserted by the tests (on both engines, except `arrays`,
which is interpreter-only for now).

## What's in the prototype

This is the full language (the interpreter). The compiled subset is
listed under "Compiler + bytecode VM" below.

- **Variables**: `let x = 1`, `state x = 1` (alias for now — it will mean
  reactive UI state), optional `let mut`, reassignment, compound
  assignment (`+= -= *= /= %=`), block scoping with shadowing. Using or
  assigning an undeclared variable is an error.
- **Types**: `int` (i64), `float` (f64), `bool`, `string`, `array`,
  `range`, `function`, `nil`. Annotations are optional
  (`let x: int = 5`, `fn f(a: int) -> int`) and are **checked at runtime**
  by the interpreter — the stand-in for the static checker + inference in
  the design. A declared `float` accepts an `int` (coerced); nothing else
  converts implicitly. The compiler accepts `int`/`bool`/`string`/`any`
  annotations and erases them unchecked.
- **Operators**: `+ - * / %` (string `+` concatenates; int/int stays int),
  `== != < <= > >=`, `&&`/`and`, `||`/`or` (short-circuit), `!`/`not`,
  unary `-`. Interpreter conditions must be `bool` — no truthiness.
  Integer overflow and division by zero are interpreter errors, never
  silent wraps (the bytecode VM wraps on overflow; see limits below).
- **Control flow**: `if` / `else if` / `else`, `while`, `for x in ...`
  over ranges (`0..10`, `1..=10`), arrays, and strings; `break`,
  `continue`.
- **Functions**: `fn name(params) { ... }`, `return`, recursion,
  closures (a function captures its defining scope; nested `fn` works),
  first-class values. Call depth is capped (512) with a clean error
  instead of a host stack overflow.
- **Strings**: Unicode, escapes (`\n \t \r \0 \" \\ \{ \}`; unknown
  escapes are an error), and interpolation `"{expr}"` exactly like the
  DESIGN.md sketch (`"شمارنده: {count}"`). A string literal is always
  a string, including a lone `"{x}"`, on both engines.
- **Persian first-class**: Persian string literals, Persian identifiers
  (including ZWNJ, e.g. `می‌خواهم`), Persian/Arabic-Indic digits in
  numeric literals (`۱۲۳` = 123). Identifiers are matched exactly
  (`x۲` and `x2` are different names). Keywords are English for now;
  Persian keyword aliases are still TBD in DESIGN.md.
- **Arrays**: literals `[1, 2, 3]`, indexing `a[0]`, index assignment,
  `push`, `len`, `for-in`, element-wise `==`. String indexing returns a
  one-character string; `len` counts characters, not bytes.
- **Builtins**: `print(...)` (space-separated, newline; zero arguments
  prints an empty line), `len`, `str`, `int`, `float`, `type_of`,
  `push`. See [`SYNTAX.md`](SYNTAX.md) for the full syntax and semantics
  reference (including the compiled-subset differences).
- **Comments**: `//` line, `#` line, and `/* ... */` block, everywhere.
  Semicolons optional.
- **Errors**: lex/parse/runtime/compile errors all carry line + column,
  e.g. `error: runtime error at line 1, column 7: undefined variable
  \`nope\``, and `line 2, column 9: unsupported in compiled subset:
  float literal ...` from the compiler, with hints where they help.

## Grammar (EBNF-ish)

This is the single shared syntax both engines parse.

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
comment    = "//" { char } | "#" { char } | "/*" { char } "*/" ;
```

## How this maps to the DESIGN.md hybrid decision

| Design decision | Prototype status |
|---|---|
| Friendly, readable syntax | ✅ braces + optional semicolons, `and`/`or`/`not` aliases |
| Type inference, annotations where they matter | ⚠️ annotations parse; interpreter runtime-checks, compiler erases; inference + static checking are next |
| Declarative UI built in (`app`/`view`/`state`) | ❌ not yet — `state` is a `let` alias; UI layer is a later milestone |
| Static checking, no null, errors as values | ⚠️ no truthiness / no implicit conversion / overflow errors in the interpreter now; `nil` exists in the prototype, errors-as-values not yet |
| Persian strings + RTL first-class | ✅ strings, identifiers, digits, interpolation (RTL rendering is the OS text stack's job, already in the kernel) |
| English keywords, Persian alias TBD | ✅ English; alias still TBD |
| AOT compile to native per architecture | ⚠️ bytecode compile + VM on ParsaOS landed (M15); native AOT not yet — see the `asm` note below |
| Memory-safe, sandboxed capabilities | ⚠️ no pointers in the language; sandboxing arrives with running on ParsaOS |
| One file = one app | ✅ for scripts; packages/modules not yet |

## NOT yet (deliberately)

- Declarative UI (`app`, `view`, `column`, `button`, reactive `state`)
- Static type checking and inference (annotations are runtime-checked
  by the interpreter, erased by the compiler)
- Native AOT compilation (bytecode VM + running on ParsaOS landed in M15)
- Modules/imports, packages, structs/records, pattern matching
- Errors as values (`Result`-style), string methods, maps/dictionaries
- Persian keyword aliases, input/file/network builtins (capability-gated
  on the OS, per DESIGN.md non-negotiables)
- Inline assembly (`asm`) — design note below, not implemented

## Compiler + bytecode VM (M15, unified frontend M16)

`parsac <input.parsa> [-o output.pbc] [--run]` (default output: input
path with `.pbc`). It parses with the shared frontend and compiles
this subset of the AST to `PBC1` bytecode (format/opcodes in
`src/pbc/bytecode.rs`, unchanged since M15 — recompiling
`examples/hello.parsa` still produces the checked-in
`examples/hello.pbc` byte for byte, asserted by a test):

- `let`/`state` **with an initializer** (top-level = globals, in
  functions/blocks = local slots), optional `mut`, block scoping and
  shadowing, assignment and compound assignment (`+= -= *= /= %=`)
- top-level `fn` with recursion and `return` (hoisted: callable
  before its declaration point when compiled)
- `if`/`else if`/`else`, `while`, `for x in a..b` / `a..=b` over a
  range (bounds evaluated once; assigning to `x` in the body does
  not affect iteration), `break`, `continue`, bare blocks
- `print(...)` as a statement, any number of arguments
  (space-separated, like the interpreter); expression statements
- int/bool/string values; integers in ASCII or Persian ۰-۹ /
  Arabic-Indic ٠-٩ digits; UTF-8 strings with escapes and `{expr}`
  interpolation; Persian identifiers
- `+ - * / %`, comparisons, `&&`/`||`/`and`/`or` (short-circuit),
  unary `-`/`!`/`not`, string concatenation with `+`
- `int`/`bool`/`string`/`any` type annotations (accepted, erased,
  not checked)

Outside the subset — each is a clean compile error with line/column
naming the construct, e.g. `line 3, column 14: unsupported in
compiled subset: array literal \`[...]\` (arrays are
interpreter-only for now)`:

- floats, arrays, indexing and index assignment, `for` over
  arrays/strings, ranges as values, `nil`, variables without an
  initializer, `float`/`array`/`nil` annotations
- closures, nested `fn`, first-class functions (calling a variable,
  passing a function as a value)
- builtins other than statement `print` (`len`, `str`, `int`,
  `float`, `type_of`, `push`), and `print(...)` used as an
  expression
- duplicate top-level `let`/`fn` names, a `fn` sharing a global's
  name, `fn print` / `fn main` (reserved), `break`/`continue`
  outside a loop, undefined variables / unknown functions / wrong
  argument counts (resolved at compile time, so `false && nope` is
  a compile error even though the interpreter short-circuits it)

Known semantic differences of the compiled engine (write
define-before-use, bool conditions, and in-range arithmetic for
programs that must behave identically on both):

- Top-level `fn`s and globals are hoisted by the compiler (globals
  start as `0`); the interpreter defines them in order and errors
  on use-before-declaration.
- The VM is dynamically typed with truthiness (`if 1 { ... }` runs
  compiled, errors interpreted), integer overflow wraps instead of
  erroring, and string ordering comparisons (`"a" < "b"`) are a VM
  type error (`==`/`!=` on strings work).
- A function that returns no value (or falls off the end) yields
  `0` compiled, `nil` interpreted; `return` in main ends the
  compiled program, and is an interpreter error.
- Annotations are not checked when compiled.

Files:

- `src/pbc/compiler.rs` — shared AST → `PBC1` bytecode; the module
  docs list the subset and the unsupported constructs.
- `src/pbc/bytecode.rs` — opcode/format table.
- `src/pbc/vm.rs` — reference host VM used by the tests.
- `src/bin/parsac.rs` — the compiler CLI.
- `examples/hello.parsa` / `examples/hello.pbc` — sample app compiled
  and committed so the kernel can `include_bytes!` it; a test asserts
  the checked-in `.pbc` matches a fresh compile byte for byte.
- `tests/lang_tests.rs` — compiler + reference VM tests.
- `tests/unified.rs` — same-source/both-engines tests and
  unsupported-construct error tests.

The in-kernel VM (`kernel/arch/aarch64/src/vm.rs`) is memory-safe by
construction: no raw pointers or memory opcodes, bounded operand
stack (256), validated locals/globals/string/function indices,
1,000,000-instruction budget, 64 KiB output cap, all bytecode reads
bounds-checked. `make test-parsa` in `kernel/arch/aarch64/` verifies
it in QEMU (screenshot `docs/screenshot-m15.png`).

## Future: inline assembly (`asm`) — design note only

The author asked for assembly support too («از زبان اسمبلی هم استفاده کن»).
Not implemented, and deliberately not in the prototype yet; this is
the sketch to decide from later:

```rust
// Sketch only — does not parse today.
fn raw_counter() -> int {
    unsafe asm aarch64 {
        "mrs {out}, cntvct_el0"   // typed operands, declared clobbers
    }
    unsafe asm x86_64 {
        "rdtsc"                   // per-architecture block;
                                  // other arches need a fallback
    }
}
```

- **Capability-gated and `unsafe`, never default.** Inline asm can
  break every guarantee in DESIGN.md (memory safety, sandboxing,
  RTL/text correctness is the least of it), so it would only be
  available to apps explicitly granted a raw-asm capability
  (system/driver apps), inside an explicit `unsafe` block, with
  typed operands and declared register clobbers — no arbitrary
  jumps into the runtime, no ambient authority.
- **Per-architecture blocks** (`aarch64`, `x86_64`, ...): the
  compiler picks the block for the target and errors (or requires a
  portable fallback block) when none matches, so one source file
  stays one app across architectures.
- **Why not yet:** the safety/capability model does not exist yet;
  the `PBC1` bytecode format has no native-code opcode and the
  kernel VM is deliberately memory-safe with no raw-pointer or
  memory opcodes, so compiled apps cannot carry machine code today;
  and the host interpreter cannot execute target assembly. It needs
  the capability system, a native AOT backend (or a new, separately
  reviewed bytecode escape), a per-arch assembler/encoder, and a
  security review first. Safer near-term alternative for the same
  needs: capability-gated intrinsic/syscall builtins (e.g. a timer
  or framebuffer builtin) that the OS implements and checks.

## Layout

- `src/lexer.rs` — the shared tokenizer (Persian digits/identifiers,
  interpolation, `//` + `#` + `/* */` comments)
- `src/ast.rs` — the shared AST, every node carries line/column
- `src/parser.rs` — the shared recursive-descent parser
- `src/interp.rs` — tree-walking evaluator, scopes, closures, builtins
- `src/main.rs` — interpreter CLI: file / `-e` / stdin / REPL
- `src/bin/parsac.rs` — compiler CLI
- `src/pbc/` — compiler (`compiler.rs`), bytecode format
  (`bytecode.rs`), reference host VM (`vm.rs`); no lexer/parser of
  its own since M16
- `src/lib.rs` — `run_source()` (interpreter) + `compile`/`run_bytes`
  (compiler/VM) embedding APIs, used by the tests
- `examples/*.parsa` (+ `hello.pbc`) — runnable examples, outputs asserted
- `tests/integration.rs` — interpreter end-to-end tests
- `tests/lang_tests.rs` — compiler/VM tests
- `tests/unified.rs` — one-frontend/two-engines tests

## Next steps (proposed)

1. Decide the real name + extension, and Persian keyword aliases.
2. Static checker pass (types + inference) over the shared AST, so
   annotation errors become compile-time on both engines.
3. Grow the compiled subset (floats/arrays/closures need new VM
   values/opcodes, in the kernel VM too) or keep it as the stable
   app subset; structs + errors-as-values; modules.
4. Declarative UI syntax (`app`/`view`) parsed to an AST the future GUI
   can render — first on the host, then on ParsaOS userspace.
5. Capability model first, then decide on the `asm` escape hatch
   (note above) and a native AOT backend once the language surface
   settles.
