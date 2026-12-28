# ParsaLang (ParsaOS application language)

Milestone 15 brings a real, end-to-end language toolchain for ParsaOS:
a host compiler (`parsac`) turns `.parsa` source into compact `PBC1`
bytecode, and a small `no_std` bytecode VM inside the kernel executes
that bytecode as the first native app.

## Language subset (M15)

- `let name = expr` (also `state name = expr`) variables; top-level
  `let`/`state` creates a global, declarations inside functions/blocks
  are function-local slots.
- `fn name(a, b) { ... }` functions with recursion and `return`.
- Statements: assignment, `if ... { } else { }` (including `else if`),
  `while ... { }`, `print(expr)`, expression statements (calls).
- Expressions: integers (ASCII or Persian `۰-۹`/Arabic-Indic `٠-٩`
  digits), booleans `true`/`false`, strings, `+ - * / %`, comparisons
  `== != < <= > >=`, unary `-` and `!`, string concatenation with `+`.
- Strings are UTF-8 (Persian first-class), support `\n \t \" \\ \{ \}`
  escapes, and `{expr}` interpolation (expressions inside braces can be
  any expression; `\{` / `\}` produce literal braces).
- Identifiers are Unicode letters, so Persian variable/function names
  work (`let شمارنده = ۲`).
- Comments start with `#` and run to end of line.

Not yet implemented from `DESIGN.md`: declarative `app`/`view` UI,
arrays, closures, static type inference, Persian keyword aliases, AOT.

## Toolchain

```sh
cd lang
cargo test                              # compiler + reference VM tests
cargo run --bin parsac -- examples/hello.parsa --run
# -> examples/hello.pbc (413 bytes, 3 functions, 7 strings) and its output
```

`parsac <input.parsa> [-o output.pbc] [--run]`

- `src/lexer.rs`, `src/parser.rs` — tokens + recursive-descent AST.
- `src/compiler.rs` — AST → `PBC1` bytecode (`src/bytecode.rs` has the
  opcode/format table).
- `src/vm.rs` — reference host VM used in `cargo test` to check output.
- `examples/hello.parsa` / `examples/hello.pbc` — sample app compiled and
  committed so the kernel can `include_bytes!` it; a unit test asserts
  the checked-in `.pbc` matches a fresh compile of the `.parsa`.
- `examples/counter.parsa` — `state`/`while`/function sample.

## Bytecode VM inside ParsaOS

`kernel/arch/aarch64/src/vm.rs` implements the same `PBC1` interpreter
in `no_std` Rust with `alloc`. It is memory-safe by construction: no
raw pointers or memory opcodes, bounded operand stack (256), validated
locals/globals/string/function indices, 1,000,000-instruction budget,
and 64 KiB output cap. All bytecode reads are bounds-checked.

The shell command `parsa` runs the embedded `hello.pbc`; output appears
in the GUI terminal (shaped by the RTL renderer) and on serial as
`[parsa] ...`. `make test-parsa` in `kernel/arch/aarch64/` verifies it
in QEMU (see `docs/screenshot-m15.png`).
