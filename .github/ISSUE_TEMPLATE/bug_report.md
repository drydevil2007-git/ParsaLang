---
name: Bug report
about: Report a defect in ParsaOS, ParsaLang, the build or the tests
title: "[bug] "
labels: bug
---

## What happened

A clear description of the bug and what you expected instead.

## How to reproduce

Commands, QEMU options, or a minimal `.parsa` snippet that triggers it.

## Evidence

- Serial log (`qemu*.log`) or the relevant excerpt
- Screenshot or test output, if applicable
- `rustc --version`, `qemu-system-* --version`, host OS

## Component

- [ ] aarch64 kernel
- [ ] x86_64 kernel (desktop / Win32 / BIOS / ISO)
- [ ] ParsaLang language (`lang/`)
- [ ] packages / App Store / updates
- [ ] tools / CI / docs

## Additional context

Anything else that helps (recent changes, whether it passes in CI, workarounds).
