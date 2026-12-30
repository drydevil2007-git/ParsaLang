# Contributing to ParsaLang

Thanks for your interest in ParsaLang (the ParsaOS desktop OS and its
independent ParsaLang language). Contributions of all sizes are welcome:
bug reports, documentation fixes, tests, small features, and help with
the roadmap in [`ROADMAP.md`](ROADMAP.md).

## Ground rules

- Be respectful and technical. Discuss ideas, not people.
- Never commit secrets, tokens or private keys. The demo keys in
  `tools/build_licenses.py` and `tools/build_updates.py` are public test
  material and must stay that way.
- Keep milestones verifiable: every change should be testable locally
  (host test or QEMU test) and fail loudly if evidence is missing.
- Be honest about limits: when something is partial or untested, say so
  in the README/docs instead of overclaiming.
- Do not weaken or delete an existing test to make a change pass. If a
  test expectation legitimately changes (for example a seeded file count
  grows), update it deliberately in the same commit and explain why.

## Repository layout

- `kernel/arch/aarch64/` — ARM64 kernel (main desktop: GUI, shell, ramfs,
  packages, App Store, updates, network/browser, audio, USB) and its QEMU
  test drivers (`*_test.py`, `Makefile`).
- `kernel/arch/x86_64/` — x86_64 kernel (desktop, PE/DLL ring-3 profile,
  bare-metal BIOS/GRUB boot) and its QEMU test drivers.
- `kernel/text/`, `kernel/input/` — RTL shaping and Persian keymap data.
- `lang/` — ParsaLang: shared lexer/parser/AST, interpreter, PBC1
  compiler/VM, CLI (`parsalang`, `parsac`), examples, tests, syntax
  reference ([`lang/SYNTAX.md`](lang/SYNTAX.md),
  [`lang/SYNTAX.fa.md`](lang/SYNTAX.fa.md)).
- `apps/` — fixtures and sample apps (generated binaries are rebuilt by
  `tools/` scripts; see the README table).
- `tools/` — host-side fixture generators and host test scripts.
- `docs/` — compatibility notes, release notes, screenshots.
- `.github/workflows/` — `m24-package.yml` (CI) and `release.yml`
  (tagged releases).

## Requirements

- Rust (stable) with targets `aarch64-unknown-none` and
  `x86_64-unknown-none`:
  `rustup target add aarch64-unknown-none x86_64-unknown-none`
- `make`, `python3`
- `qemu-system-aarch64` and `qemu-system-x86_64`
  (`sudo apt install qemu-system-arm qemu-system-x86`)
- For fixtures and the ISO: `clang`, `lld`, `zstd`, `grub-pc-bin`,
  `grub-common`, `xorriso`, `mtools`

## Build and test

Quick start (see the README for the full list):

```sh
# ParsaLang language
cargo test --manifest-path lang/Cargo.toml
cargo run --manifest-path lang/Cargo.toml --bin parsac -- lang/examples/hello.parsa --run

# aarch64
cd kernel/arch/aarch64
make build
make test-shell        # drives the shell in QEMU and asserts serial evidence
make test-m30          # App Store + signed updates (two boots)
make test-m29          # audio + USB keyboard
make test-m30-host     # host-side unit tests for the M30 modules

# x86_64
cd kernel/arch/x86_64
make test              # boot + timer ticks
make test-desktop      # desktop + PE/DLL/Win32 window
make test-bios         # bare-metal BIOS disk image
make test-iso          # GRUB multiboot ISO (needs grub-mkrescue/xorriso)
```

The QEMU test drivers print the serial log and exit non-zero when any
expected line is missing; screenshots land in `docs/screenshot-*.png`.
`ParsaLang CI` (`.github/workflows/m24-package.yml`) runs the same suite
on every push and pull request.

## Submitting a change

1. Fork the repository and create a branch from `main`.
2. Make a focused change; keep commits self-contained and explain the
   "why" in the commit message.
3. Run the relevant tests (and host tests if you touched a host-tested
   module). Update `README.md` and the milestone bullet / honest limits
   when behavior changes.
4. Do not commit generated fixtures (`apps/hello-*`, `apps/licenses/`,
   `apps/updates/`, `docs/screenshot-*.png`); CI rebuilds them with the
   scripts in `tools/`. Check `git status` before committing.
5. Open a pull request using the template. Link related issues and
   include the test evidence you ran.

## Good first contributions

- Documentation: fix typos, add worked examples to
  [`lang/SYNTAX.md`](lang/SYNTAX.md) / [`lang/SYNTAX.fa.md`](lang/SYNTAX.fa.md),
  improve `docs/COMPAT.md`.
- Tests: add edge-case tests for the ParsaLang interpreter/compiler or
  the aarch64 host-test modules (`tools/test_*_host.sh`).
- Small features from [`ROADMAP.md`](ROADMAP.md) such as an extra Win32
  API used by a small real EXE, a new Linux syscall with an ELF fixture,
  or a hardware boot test result on your own machine.

## Reporting bugs

Use the GitHub issue templates. For kernel/QEMU issues, include:

- the command you ran and the QEMU/machine options,
- the serial log (`qemu*.log`) or the relevant excerpt,
- expected vs actual behavior,
- host OS and `rustc --version` / `qemu-system-* --version`.

For security issues (for example in the demo update/dongle verification
or the ring-3 isolation), please report privately to the maintainers
instead of opening a public issue.
