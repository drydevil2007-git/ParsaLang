# App Language — Design Draft (to decide together)

Goal: a language for writing native apps for our OS. Simple enough to learn
in a weekend, safe enough that apps can't crash the system, fast enough for GUI.

## Open questions for Diti

1. Syntax flavour: Rust-like, Python-like, or something new?
2. Typing: static (compiler checks) or dynamic (flexible, slower)?
3. UI model: declarative (describe the screen, system draws it) or imperative?
4. Persian keywords option: English keywords, Persian keywords, or both?
5. Compilation: ahead-of-time native, bytecode VM, or interpreter first?

## Sketch A — declarative UI, static types, Rust-flavoured

```rust
app Counter {
    state count: int = 0

    view {
        column {
            text "شمارنده: {count}"
            button "یکی بیشتر" on_click { count += 1 }
        }
    }
}
```

## Sketch B — simple scripting, Python-flavoured

```python
count = 0

window("شمارنده"):
    label(f"شمارنده: {count}")
    button("یکی بیشتر", onclick=lambda: count += 1)
```

## Non-negotiables (proposed)

- Memory safe: no raw pointers in app code.
- Sandboxed: apps get capabilities (files, network) only by permission.
- RTL and Persian text correct by default in every UI component.
- One file = one app for small tools; packages for bigger ones.

## Decision (2026-12-28): hybrid

Diti chose a combination: simple to write like a scripting language,
strong underneath like Rust.

- Friendly, readable syntax; type inference so annotations are optional
  in simple code, required where they matter (public APIs, state).
- Declarative UI built into the language.
- Static checking at compile time; no null, errors as values.
- Persian strings and RTL first-class; keywords in English (TBD: Persian alias).
- Compiles ahead-of-time to native code for each architecture.

```rust
app Counter {
    state count = 0

    view {
        column {
            text "شمارنده: {count}"
            button "یکی بیشتر" { count += 1 }
        }
    }
}
```

## Prototype (Milestone 12)

The core language (everything except the declarative `app`/`view` UI
layer) now runs as a host interpreter: see `lang/README.md`. Working
name "ParsaLang", extension `.parsa` — both for Diti to decide.
