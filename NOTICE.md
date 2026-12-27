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

Everything else in this repository is original ParsaOS work, also under
GPL-3.0-or-later.
