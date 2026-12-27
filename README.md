# ParsaOS

A desktop operating system built from scratch in Rust, multi-architecture
from day one, with its own programming language for applications.

Inspired by justOS (which proved a small team + AI can build a real OS),
but an independent design: our kernel, our language, our rules.

## Status

- [x] ARM64 boot stub: boots on QEMU virt, PL011 UART output
- [x] Exception vectors + GIC + generic timer (1s ticks, verified in QEMU)
- [x] MMU / paging / page allocator (identity map + high-VA page, frame allocator self-test, QEMU-verified)
- [x] Framebuffer (ramfb via fw_cfg, 1280x720, bitmap font, Latin + Persian «پارسا» joined forms, tick counter in status bar; screenshot in `docs/screenshot-m4.png`)
- [ ] GUI / window system + input
- [ ] Storage / input drivers
- [ ] x86_64 port
- [ ] App language: design phase (see `lang/DESIGN.md`)
- [ ] First native app written in our language

## Layout

- `kernel/arch/aarch64/` — ARM64 kernel bring-up (working, QEMU-tested)
- `kernel/arch/x86_64/` — x86_64 port (planned)
- `lang/` — the application programming language we design together
- `apps/` — native applications
- `docs/` — architecture and design documents

## Principles

1. Multi-architecture from the start (ARM64 first, x86_64 next).
2. Persian-first where it matters: keyboard, text shaping, RTL done right.
3. Small, checkable milestones; every step verified in QEMU before moving on.
4. Apps written in our own language, designed for this OS.
