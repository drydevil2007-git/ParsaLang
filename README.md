# ParsaOS

A desktop operating system built from scratch in Rust, multi-architecture
from day one, with its own programming language for applications.

Inspired by justOS (which proved a small team + AI can build a real OS),
but an independent design: our kernel, our language, our rules. Some
parts are derived from justOS code; see `NOTICE.md` for attribution.

## License

GPL-3.0-or-later. ParsaOS is free software: you may use, study, share
and improve it under the terms in `LICENSE`. Derived parts from
[justOS](https://github.com/justapps-it/justOS) are credited in
`NOTICE.md`.

## Status

- [x] ARM64 boot stub: boots on QEMU virt, PL011 UART output
- [x] Exception vectors + GIC + generic timer (1s ticks, verified in QEMU)
- [x] MMU / paging / page allocator (identity map + high-VA page, frame allocator self-test, QEMU-verified)
- [x] Framebuffer (ramfb via fw_cfg, 1280x720, bitmap font, Latin + Persian «پارسا» joined forms, tick counter in status bar; screenshot in `docs/screenshot-m4.png`)
- [x] Persian/Arabic RTL shaping + bidi ordering vendored from justOS (`kernel/text/rtl.rs`, host tests pass; wired into the framebuffer renderer in milestone 7)
- [x] Persian ISIRI 9147 keymap data vendored from justOS (`kernel/input/keymap_fa.rs`; waiting for input drivers)
- [x] Kernel heap: 4 MiB free-list global allocator over frame-allocator memory (`alloc`: Box/Vec/String/BTreeMap self-test PASS in QEMU; vendored RTL shaping now runs in-kernel)
- [x] Keyboard input: virtio-mmio keyboard (legacy + modern transports), evdev decoding, Latin + Persian ISIRI 9147 layouts, Alt+Shift toggle, UART + framebuffer echo (QEMU sendkey-verified: `hi` + Alt+Shift + سلام; `make test-keyboard` in `kernel/arch/aarch64/`)
- [x] Persian font rendering: presentation-form glyph atlas generated from Noto Sans Arabic + Liberation Sans (OFL, `tools/gen_font.py` -> `kernel/arch/aarch64/src/font_fa.rs`, 354 glyphs incl. lam-alef, Persian digits, vowel marks); typed Persian renders shaped + joined on the framebuffer, mixed EN/FA on one baseline (QEMU sendkey-verified: `hi سلام دنیا ۱۲۳ می‌خواهم`; screenshot in `docs/screenshot-m7.png`)
- [x] Mouse + cursor: second virtio-input device (tablet absolute coordinates preferred, relative mouse also works), told apart from the keyboard by config-space EV_BITS; arrow cursor with save/restore background, hover/pressed button with click counter, coordinates in the status bar (QMP input-send-event-verified: outside click ignored, 3 inside clicks counted; `make test-mouse` in `kernel/arch/aarch64/`; screenshot in `docs/screenshot-m8.png`)
- [x] Scheduler: timer-driven preemptive round-robin kernel tasks (100 Hz timer, 100 ms quantum, 1 s tick derived; idle = boot context + tasks A/B/C on their own 64 KiB stacks with guard-frame canaries, full exception-frame context switch incl. FP/SIMD, cooperative yield via SGI; interleaved `[task A/B/C] counter=…` serial output with monotonic per-task counters, task counters + switch count in the status bar; keyboard/mouse tests still pass under preemption)
- [x] Userspace: EL0 processes as scheduler tasks (pid 1 + pid 2), each with private page tables — kernel identity blocks copied in as EL1-only (AP=00), user region at 0x8000_0000 in 4K L2/L3 pages (code RO+EL0-exec, data/stack RW+NX, guard hole; W^X for EL0), SP_EL0/TTBR0 swapped per switch; embedded hand-written EL0 program, svc syscall ABI (x8: 0=write with user-pointer validation, 1=exit, 2=getpid, 3=yield); QEMU-verified: both pids print hello + pid, kernel-pointer write rejected with -EFAULT, pid 1 exits 42, pid 2 stores to a kernel address -> EL0 data abort (FAR=0x40000000) and is killed while ticks/tasks/input continue (`make test` in `kernel/arch/aarch64/`)
- [x] Ramfs + shell: heap-backed in-memory filesystem (`BTreeMap` path -> contents, implicit one-level directories, seeded `/welcome.txt` Persian+English, `/readme`, `/notes/fa.txt`, `/notes/todo.txt`; create/read/list API) and a framebuffer terminal shell running as its own kernel task — keyboard IRQ decoder pushes decoded keys into a 256-entry ring, shell consumes them (prompt, backspace line editing, scrolling 10-row terminal replacing the old one-line input panel; header shrunk, m8 button moved into it), commands `help/echo/ls/cat/write/touch/uname/uptime/clear`, shaped Persian output (pure-Persian lines right-aligned), every line mirrored to serial as `[shell] ...` (QEMU sendkey-verified incl. `echo سلام`, write+cat round-trip, backspace fix, clear; `make test-shell` in `kernel/arch/aarch64/`; screenshot in `docs/screenshot-m11.png`). Files are memory-only until a storage driver lands
- [x] GUI / window manager (Milestone 13): backbuffered 1280x720 desktop compositor with draggable titlebar windows, click-to-focus / raise z-order, close boxes, an arrow cursor and a unified virtio-input driver that distinguishes keyboard vs tablet by config-space EV_BITS (either command-line order); a heap-backed ramfs (seeded `/welcome.txt`, `/readme`, `/notes/fa.txt`, `/notes/todo.txt`) with a terminal shell (`help/ls/cat/echo/write/touch/rm/open/windows/uname/uptime/clear`) and a Persian/English file viewer rendering shaped RTL text from the generated 24px glyph atlas (`font_fa.rs`) — QMP pointer + HMP sendkey verified: focus/drag/close viewer, reopen with `open /notes/fa.txt`, Persian `echo سلام دنیا`, write+cat round-trip; `make test-gui` in `kernel/arch/aarch64/`; screenshot in `docs/screenshot-m13.png`. Files are memory-only until the storage driver lands
- [x] Storage driver (Milestone 14): polled virtio-mmio `virtio-blk` driver (modern v2 + legacy v1 transports, 512-byte sector read/write, optional `VIRTIO_BLK_F_FLUSH`, read-only detection, capacity from config space) plus a tiny `ParsaFS1` whole-ramfs snapshot format (sector-0 superblock, version/file-count/payload-length/FNV-1a checksum, paths + bytes stream) mapped onto the `sync` shell command and boot-time restore — QEMU-verified across two boots with the same 1 MiB raw disk: boot 1 detects 2048 sectors (legacy transport, flush), sector read/write self-test PASS, `write /notes/persist.txt saved-across-reboots` + `sync` writes 5 files (510 bytes), disk magic `PARSAFS1`; boot 2 loads 5 files from disk before the shell starts and `cat`/`ls` show the persisted file; a third boot with `-global virtio-mmio.force-legacy=false` verifies the modern (v2) transport reads the same snapshot (`make test-blk` in `kernel/arch/aarch64/`; screenshot in `docs/screenshot-m14.png`)
- [ ] x86_64 port
- [x] App language (Milestone 15): ParsaLang (`.parsa`) host compiler `parsac` in `lang/` — lexer/parser/compiler to compact `PBC1` bytecode (variables/globals, functions + recursion, `if/else`, `while`, arithmetic/comparison operators, UTF-8 Persian strings with escapes and `{expr}` interpolation, Persian identifiers and ۰–۹ digits, `#` comments), plus a reference host VM; `cargo test` 13 tests green (compiler output determinism, checked-in `examples/hello.pbc` freshness, runtime/compile error cases; see `lang/README.md`). Declarative UI, static inference, arrays/closures and AOT are still future work. (The M12 tree-walking interpreter described in older docs is not present in `main`; this PR replaces that bullet with the implemented M15 toolchain)
- [x] First native app written in our language: `lang/examples/hello.parsa` compiled to 413-byte `PBC1` `hello.pbc`, embedded in the kernel and run by the no_std bytecode VM (`kernel/arch/aarch64/src/vm.rs`: bounds-checked operands, 256-slot stack, 1M-instruction budget, 64 KiB output cap) via the shell command `parsa`; QEMU-verified output in both the GUI terminal and serial (`[parsa] سلام 0!`, `شمارش کامل شد: 3`, `ParsaLang on ParsaOS: 42`, `6! = 720`, 148 instructions; `make test-parsa` in `kernel/arch/aarch64/`; screenshot in `docs/screenshot-m15.png`)

## Layout

- `kernel/arch/aarch64/` — ARM64 kernel bring-up (working, QEMU-tested)
- `kernel/arch/x86_64/` — x86_64 port (planned)
- `kernel/text/` — RTL shaping/bidi (GPL, derived from justOS; `cargo test` there)
- `kernel/input/` — keyboard layout data (Persian ISIRI 9147)
- `lang/` — the application programming language: design in `lang/DESIGN.md`, working prototype interpreter + examples in `lang/README.md` / `lang/examples/`
- `apps/` — native applications
- `docs/` — architecture and design documents
- `tools/` — host-side generators (e.g. `gen_font.py` for the glyph atlas)

## Principles

1. Multi-architecture from the start (ARM64 first, x86_64 next).
2. Persian-first where it matters: keyboard, text shaping, RTL done right.
3. Small, checkable milestones; every step verified in QEMU before moving on.
4. Apps written in our own language, designed for this OS.
