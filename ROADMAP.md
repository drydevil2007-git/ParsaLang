# ParsaLang Roadmap

ParsaLang is the public home of the **ParsaOS** desktop OS and the
**ParsaLang** application language. The original roadmap (milestones
M1–M30: kernel, MMU/scheduler, framebuffer + Persian shaping, GUI, ramfs +
ParsaFS, ParsaLang interpreter/compiler/VM, ELF/dynamic linking, packages,
x86_64 kernel + desktop, Win32 PE/DLL profile, SQL database, PDF printing,
dongle, network + browser, audio, USB keyboard, bare-metal x86_64 boot,
App Store, signed system updates) is complete and verified in CI.

This file lists what remains, with concrete next steps. Items are also
tracked as GitHub issues with the `roadmap` label.

## 1. Keep CI green on `main` (ongoing)

Status: `ParsaLang CI` runs on every push and PR — ParsaLang tests, host
tests (package decoder, M27–M30), all aarch64 QEMU tests and all x86_64
QEMU tests including bare-metal BIOS, GRUB ISO and OVMF UEFI boot plus
Intel HDA audio and xHCI USB keyboard. Cargo registry/build caches are in
place and `main` is protected (the `build-test` check is required).

Next steps:

- Keep watching timing-sensitive tests (audio WAV frame tolerance, QEMU
  boot delays) and replace fixed sleeps with readiness polling where they
  show any flake.
- Keep the release workflow (`ParsaLang Release`, tag `v*`) as the only
  publisher.

## 2. Real hardware

Status: on aarch64, audio (`virtio-snd` + WAV backend) and USB
(`qemu-xhci` + `usb-kbd`) are verified in QEMU. On x86_64, Intel HDA PCI
audio (440 Hz boot self-test), xHCI USB boot keyboard and three boot
paths — own BIOS MBR + stage2 loader, GRUB BIOS ISO and GRUB/OVMF UEFI
ISO (with a Bochs VBE fallback when firmware gives no GOP framebuffer) —
are verified in QEMU. Physical hardware is still untested.

Next steps:

- **x86_64 physical PCs**: test the BIOS disk image, BIOS ISO and UEFI
  ISO on at least two real machines (Intel + AMD GPUs, legacy BIOS and
  UEFI); collect the VBE/GOP mode list and serial/VGA evidence; add a USB
  boot image writer script (`dd` instructions) and fallback to 1024x768
  layouts if no 1280x720-or-larger 32bpp mode exists.
- **aarch64 physical boards**: add UEFI/ACPI discovery (read MCFG/ECAM and
  device paths instead of the hard-coded QEMU virt ECAM window), test on a
  Raspberry Pi 4 or an ARM server with EDK2 UEFI, add an Intel HDA driver
  for ARM boards alongside virtio-snd, and handle USB hotplug/ports
  behind hubs.
- **Audio/USB depth**: audio capture/volume controls, HDA interrupt-driven
  streams, xHCI event interrupts, USB hotplug/hubs/mice/mass storage.
- **Storage**: AHCI/NVMe disk support and a hardware test matrix in
  `docs/HARDWARE.md` once results exist.

Acceptance: a reproducible boot + keyboard + audio demo on at least two
physical machines, with logs/photos linked from the issue.

## 3. Linux and Windows compatibility

Status: Linux profile runs one static/dynamic ELF process at a time with
a writable ramfs, explicit directories, pipes, dup/fcntl, ftruncate,
getdents64, rename/unlink/mkdir/stat/access and nanosleep (fixture
`/fs.elf`); Windows profile loads PE32+ EXEs/DLLs with ordinal imports,
forwarded exports, real `WndProc` dispatch and heap/file/command-line
Win32 APIs (`winapp.exe` + `winlib.dll` fixtures).

Next steps:

- **Linux**: process creation (`fork`/`clone`/`execve`/`wait4`), signals,
  sockets/eventfd/timerfd, `statx`, then run real binaries (busybox,
  tinycc, simple CLI tools) in CI.
- **Dynamic linking**: symbol versions, lazy binding/`dlopen`, TLS surplus,
  `DT_TEXTREL` handling.
- **Windows**: TLS, `DllMain`, real disk-backed file I/O, more
  `kernel32`/`user32`/`gdi32` calls (registry stubs, timers, common
  controls, GDI drawing), multiple concurrent apps, and test real small
  Win32 EXEs.
- **Packaging**: dependency upgrades (`install` over an older version),
  reverse-dependency-aware removal, richer package formats.

## 4. ParsaLang language

Status: full interpreter + PBC1 compiler/VM, Persian-first lexing and
strings, syntax reference in [`lang/SYNTAX.md`](lang/SYNTAX.md) /
[`lang/SYNTAX.fa.md`](lang/SYNTAX.fa.md).

Next steps:

- Static type checker + inference over the shared AST so annotation
  errors become compile-time on both engines.
- Declarative UI syntax (`app`/`view`/`column`/`button`, reactive `state`)
  rendered by the GUI, first on the host then in ParsaOS userspace.
- Structs/records, modules/imports, `Result`/errors-as-values, string
  methods, maps; grow the compiled subset (floats/arrays/closures) and
  both VMs together.
- Persian keyword aliases; capability model and OS builtins (file, time,
  framebuffer) before considering inline `asm` or a native AOT backend.

## 5. Contributors and community

Status: public repository, issue/PR templates, `CONTRIBUTING.md`,
syntax reference and roadmap.

Next steps:

- Label a handful of `good first issue` tasks from the sections above.
- Add `docs/ARCHITECTURE.md` with a subsystem map and boot-flow diagrams.
- Regular tagged releases (see `docs/RELEASE_NOTES.md`) and a changelog
  entry per release.
- A community channel and a showcase page of apps/screenshots.

## 6. App Store and updates (follow-ups)

- Remote catalog/repository download (HTTPS client + package signatures).
- Update key rotation, multiple trusted keys, and delta updates.
- Kernel/initrd image updates (currently only ramfs files are updated).

---

Want to help? Pick an issue, read [`CONTRIBUTING.md`](CONTRIBUTING.md),
and open a draft PR early so we can discuss the approach.
