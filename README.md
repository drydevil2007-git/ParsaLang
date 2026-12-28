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
- [x] Keyboard input: virtio-mmio keyboard (legacy + modern transports), evdev decoding, Latin + Persian ISIRI 9147 layouts, Alt+Shift toggle, UART + framebuffer echo (QEMU sendkey-verified: `hi` + Alt+Shift + سلام; `make test-keyboard` in `kernel/arch/aarch64/ + kernel/arch/x86_64/ (bring-up stub: multiboot/PVH -> long mode, serial, IDT+PIT ticks; `make -C kernel/arch/x86_64 test`)`)
- [x] Persian font rendering: presentation-form glyph atlas generated from Noto Sans Arabic + Liberation Sans (OFL, `tools/gen_font.py` -> `kernel/arch/aarch64/src/font_fa.rs` + chunk modules in `src/font_fa/`, 354 glyphs incl. lam-alef, Persian digits, vowel marks); typed Persian renders shaped + joined on the framebuffer, mixed EN/FA on one baseline (QEMU sendkey-verified: `hi سلام دنیا ۱۲۳ می‌خواهم`; screenshot in `docs/screenshot-m7.png`)
- [x] Mouse + cursor: second virtio-input device (tablet absolute coordinates preferred, relative mouse also works), told apart from the keyboard by config-space EV_BITS; arrow cursor with save/restore background, hover/pressed button with click counter, coordinates in the status bar (QMP input-send-event-verified: outside click ignored, 3 inside clicks counted; `make test-mouse` in `kernel/arch/aarch64/`; screenshot in `docs/screenshot-m8.png`)
- [x] Scheduler: timer-driven preemptive round-robin kernel tasks (100 Hz timer, 100 ms quantum, 1 s tick derived; idle = boot context + tasks A/B/C on their own 64 KiB stacks with guard-frame canaries, full exception-frame context switch incl. FP/SIMD, cooperative yield via SGI; interleaved `[task A/B/C] counter=…` serial output with monotonic per-task counters, task counters + switch count in the status bar; keyboard/mouse tests still pass under preemption)
- [x] Userspace: EL0 processes as scheduler tasks (pid 1 + pid 2), each with private page tables — kernel identity blocks copied in as EL1-only (AP=00), user region at 0x8000_0000 in 4K L2/L3 pages (code RO+EL0-exec, data/stack RW+NX, guard hole; W^X for EL0), SP_EL0/TTBR0 swapped per switch; embedded hand-written EL0 program, svc syscall ABI (x8: 0=write with user-pointer validation, 1=exit, 2=getpid, 3=yield); QEMU-verified: both pids print hello + pid, kernel-pointer write rejected with -EFAULT, pid 1 exits 42, pid 2 stores to a kernel address -> EL0 data abort (FAR=0x40000000) and is killed while ticks/tasks/input continue (`make test` in `kernel/arch/aarch64/`)
- [x] Ramfs + shell: heap-backed in-memory filesystem (`BTreeMap` path -> contents, implicit one-level directories, seeded `/welcome.txt` Persian+English, `/readme`, `/notes/fa.txt`, `/notes/todo.txt`; create/read/list API) and a framebuffer terminal shell running as its own kernel task — keyboard IRQ decoder pushes decoded keys into a 256-entry ring, shell consumes them (prompt, backspace line editing, scrolling 10-row terminal replacing the old one-line input panel; header shrunk, m8 button moved into it), commands `help/echo/ls/cat/write/touch/uname/uptime/clear`, shaped Persian output (pure-Persian lines right-aligned), every line mirrored to serial as `[shell] ...` (QEMU sendkey-verified incl. `echo سلام`, write+cat round-trip, backspace fix, clear; `make test-shell` in `kernel/arch/aarch64/`; screenshot in `docs/screenshot-m11.png`). Files persist via the milestone-14 ParsaFS snapshot (`sync`)
- [x] GUI / window manager (Milestone 13): backbuffered 1280x720 desktop compositor (`kernel/arch/aarch64/src/gui.rs`) with draggable titlebar windows, click-to-focus / raise z-order, close boxes, topbar (layout EN/FA, focus, scheduler counters, tick) and an arrow cursor; the milestone-11 shell runs in a terminal window (its task, key ring and shaped RTL rendering kept — the fixed terminal panel and milestone-8 click button are superseded) next to a Persian/English file viewer rendering shaped RTL text from the chunked 36px glyph atlas (drawn scaled 2/3); shell gained `open`/`windows`/`terminal`/`rm` — QMP pointer + HMP sendkey verified: focus/drag/close viewer, reopen with `open /notes/fa.txt`, Persian `echo سلام دنیا`, write+cat round-trip, drag terminal, scheduler/EL0 tasks running underneath (`make test-gui` in `kernel/arch/aarch64/`; screenshot in `docs/screenshot-m13.png`)
- [x] Storage driver (Milestone 14): polled virtio-mmio `virtio-blk` driver (`src/blk.rs`, modern v2 + legacy v1 transports, 512-byte sector read/write, optional `VIRTIO_BLK_F_FLUSH`, read-only detection, capacity from config space) plus a tiny `ParsaFS1` whole-ramfs snapshot format (sector-0 superblock, version/file-count/payload-length/FNV-1a checksum, paths + bytes stream) behind the `sync` shell command and boot-time restore; ramfs split into `src/ramfs.rs` (byte contents, shared by shell/GUI/ParsaFS) — QEMU-verified across boots with the same 1 MiB raw disk: boot 1 detects 2048 sectors (legacy, flush), sector read/write self-test PASS, `write /notes/persist.txt saved-across-reboots` + `sync` writes 5 files, disk magic `PARSAFS1`; boot 2 loads the snapshot before the shell starts and `cat`/`ls` show the persisted file; boot 3 with `-global virtio-mmio.force-legacy=false` verifies the modern transport reads it too (`make test-blk`; screenshot in `docs/screenshot-m14.png`; `make run-blk` for a persistent 16 MiB `parsaos.img`)
- [ ] x86_64 port (bring-up stub done: boot to long mode, serial, IDT+PIT ticks; GUI/input/userspace parity pending)
- [x] App language prototype (Milestone 12): ParsaLang (working name, `.parsa`) tree-walking interpreter on the host in `lang/` — lexer/parser/evaluator, variables, control flow, functions/closures, arrays, optional type annotations (runtime-checked for now), Persian strings/identifiers/digits + `{expr}` interpolation, line-numbered errors, REPL, examples in `lang/examples/`, `cargo test` green (see `lang/README.md`)
- [x] App language compiler + VM (Milestone 15): host compiler `parsac` (`lang/src/pbc/`, unified with the M12 interpreter on one frontend in M16, see `lang/README.md`) turns `.parsa` into compact `PBC1` bytecode (variables/globals, functions + recursion, `if/else`, `while`, arithmetic/comparison, UTF-8 Persian strings with escapes and `{expr}` interpolation, Persian identifiers and ۰–۹ digits, `#` comments), with a reference host VM; `cargo test` green incl. checked-in `examples/hello.pbc` freshness. Declarative UI, static inference, arrays/closures in the compiled subset and AOT are still future work
- [x] First native app written in our language: `lang/examples/hello.parsa` compiled to 413-byte `PBC1` `hello.pbc`, embedded in the kernel and run by the no_std bytecode VM (`kernel/arch/aarch64/src/vm.rs`: bounds-checked operands, 256-slot stack, 1M-instruction budget, 64 KiB output cap) via the shell command `parsa`; QEMU-verified output in the GUI terminal and serial (`[parsa] سلام 0!`, `شمارش کامل شد: 3`, `ParsaLang on ParsaOS: 42`, `6! = 720`, 148 instructions; `make test-parsa`; screenshot in `docs/screenshot-m15.png`)
- [x] Unified language + run from file + format detection (Milestone 16): ParsaLang interpreter and `parsac` compiler now share ONE lexer/parser/AST (duplicated M15 frontend deleted; compiled subset grew `&&`/`||`/`not`, compound assignment, multi-arg `print`, `break`/`continue`, `for` over ranges; unsupported constructs error with line:col; `hello.pbc` still byte-identical; 44 lang tests). Shell `run <file>` / `parsa <file>` loads `.pbc` bytecode from ramfs (`/hello.parsa` + `/hello.pbc` seeded) and runs it on the in-kernel VM; `.parsa` source honestly reports in-kernel compile is not available yet (host `parsac`). Shell `file <name>` detects ELF / PE (MZ) / deb (ar) / tar.gz / tar / PBC1 / `.parsa` / text by magic bytes and names the compatibility profile it would use (native Parsa / Linux / Windows / legacy Win7 / archive-extract) — step 1 of the one-button compat-profile vision in `docs/COMPAT.md`; crafted header samples seeded under `/samples/` (`make test-file`, 42 checks). Assembly: boot/exception-entry/context-switch (aarch64) and boot/long-mode/timer stub (x86_64) are hand-written asm; documented wrappers consolidated in `kernel/arch/aarch64/src/arch_asm.rs`; future `asm` escape hatch designed in `lang/README.md` (not implemented)
- [x] justOS-style UI redesign (Milestone 17): desktop restyled after justOS's design language (`docs/design.md` there) — rich mesh wallpaper, glass windows, floating dock (Terminal/Files/ParsaLang/Help), hover tooltips, clock and EN/FA layout; M13 drag/focus/close retained. Dock and titlebar minimize/restore interactions follow justOS desktop patterns.
- [ ] Linux ELF loader + syscall profile (Milestone 18): planned; the loader and `hello.elf` artifact described in earlier notes are not present in this checkout yet.
- [ ] Package install (Milestone 19, in progress): bounded gzip/DEFLATE and ar/.deb/ustar parsing, plus `.deb` control/data archives compressed with gzip, xz or zstd. `pkg list` and `install` extract only safe files beneath `/apps`, refusing traversal, links, duplicate paths and oversized payloads. Gzip, xz and zstd sample `.deb` files exercise the formats; runtime verification is pending.
- [ ] x86_64 desktop (Milestone 20): implement framebuffer desktop and keyboard input on the x86_64 kernel.
- [ ] Settings app + minimize (Milestone 21): implement settings controls and window minimize/restore in the desktop UI.
- [ ] Windows EXE execution (Milestone 22): build a PE32+ loader and a small executable sample with a narrow, documented Win32 API surface.

## Layout

- `kernel/arch/aarch64/` — ARM64 kernel (working, QEMU-tested); `src/main.rs` is boot + module wiring, subsystems live in `src/{exceptions,uart,mmu,fb,heap,gic_timer,sched,user,elf,input,ramfs,blk,gui,vm,shell,handlers,filetype}.rs`, glyph atlas chunks in `src/font_fa/` (each file <55KB)
- `kernel/arch/x86_64/` — x86_64 port (bring-up stub: multiboot/PVH -> long mode, serial, IDT+PIT)
- `kernel/text/` — RTL shaping/bidi (GPL, derived from justOS; `cargo test` there)
- `kernel/input/` — keyboard layout data (Persian ISIRI 9147)
- `lang/` — the application programming language: design in `lang/DESIGN.md`, M12 prototype interpreter + M15 `parsac` PBC1 compiler/reference VM + examples in `lang/README.md` / `lang/examples/`
- `apps/` — native applications (plus `apps/hello-linux/`: the M18 Linux ELF test program)
- `docs/` — architecture and design documents (incl. `docs/COMPAT.md`: one-button compatibility profiles for exe/deb/tar.gz apps)
- `tools/` — host-side generators (e.g. `gen_font.py` for the glyph atlas)

## Principles

1. Multi-architecture from the start (ARM64 first, x86_64 next).
2. Persian-first where it matters: keyboard, text shaping, RTL done right.
3. Small, checkable milestones; every step verified in QEMU before moving on.
4. Apps written in our own language, designed for this OS.
