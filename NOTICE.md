# NOTICE

ParsaOS is free software, licensed under the GNU General Public License
version 3 or later (GPL-3.0-or-later); see `LICENSE`.

ParsaOS is an independent project, but some parts are derived from
**justOS** (https://github.com/justapps-it/justOS), also GPL-3.0-or-later,
by the justOS authors. We thank them for building in the open. Derived
files keep their attribution headers and are listed here:

| ParsaOS file | Derived from (justOS) | Changes |
|---|---|---|
| `kernel/text/rtl.rs` | `system/libs/justgfx/src/rtl.rs` | Removed the justOS font-atlas dependency (`crate::extra::Extra` / `LETTERS`); `ours()` made public; upstream `rtl_cases.txt` test replaced with self-contained tests; shaping/bidi logic otherwise unchanged |
| `kernel/input/keymap_fa.rs` | `system/kernel/src/dev/keymap.rs` | Extracted only the Persian ISIRI 9147 tables (`FA`, `FA_LETTERS`, `COMMON`) as data; no driver/translate logic. The Fa layout was originally contributed to justOS by Diti (justOS PR #28) |

## ParsaLang

ParsaLang — the application language in `lang/` (lexer, parser,
interpreter, PBC1 bytecode compiler and both VMs, including the
in-kernel `kernel/arch/aarch64/src/vm.rs`) — is an **original,
independent implementation**: no justOS-derived code and no
third-party crate dependencies. The justOS-derived files listed in the
table above are OS text/keymap components (`kernel/text/rtl.rs`,
`kernel/input/keymap_fa.rs`), not parts of the language.

## Design

The desktop look (milestone 17) follows justOS's published design
language (`docs/design.md` in justOS): glass surfaces and their
colours/opacities (#10121A glass, white/muted text, success green,
orange close control), corner radii, and the floating dynamic bar.
Design tokens and layout ideas are borrowed from justOS
(GPL-3.0-or-later, see above); the rendering code in
`kernel/arch/aarch64/src/gui.rs` is ParsaOS's own.

## Fonts

The glyph atlas in `kernel/arch/aarch64/src/font_fa.rs` and its chunk
modules under `kernel/arch/aarch64/src/font_fa/` is generated
by `tools/gen_font.py`, which renders bitmaps from two fonts under
the **SIL Open Font License, Version 1.1** (OFL-1.1):

- **Noto Sans Arabic Regular** (Version 2.005; Copyright 2015-2020
  Google LLC) — Arabic-script presentation forms, digits, marks and
  punctuation.
- **Liberation Sans Regular** (Version 2.1.5; digitized data
  Copyright (c) 2010 Google Corporation, Copyright (c) 2012 Red Hat,
  Inc.) — Latin letters and symbols.

The atlas is a derivative of those fonts and is distributed under
the OFL-1.1, not the GPL. It is not sold by itself, and it does not
use the Reserved Font Names "Noto" or "Liberation" as its own name.
The full OFL text is available at https://scripts.sil.org/OFL .
Regenerate the atlas with `python3 tools/gen_font.py` (needs Pillow
and the two fonts installed).

## Kernel dependencies

The M24 zstd decoder currently uses the upstream `zstd-codec` 0.11 crate
([source and license](https://crates.io/crates/zstd-codec/0.11.5)), under
Apache-2.0. ParsaOS uses its `no_std` slice decoder with an explicit output
limit; no crate source is copied into this repository. This is a third-party
decoder, not a from-scratch ParsaOS implementation.

## Format specifications

`kernel/arch/aarch64/src/xz.rs` (milestone 23 XZ/LZMA2 decoder) is
original ParsaOS code written from the public format descriptions
(the .xz file format specification and the LZMA/LZMA2 format
description); no code was copied from any other implementation. The
only spec-derived constants are the format's own numbers: magic
bytes, filter/check IDs, the CRC64 polynomial (ECMA-182, reflected),
and the SHA-256 initial values / round constants (FIPS 180-4).

Everything else in this repository is original ParsaOS work, also under
GPL-3.0-or-later.
