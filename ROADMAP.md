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
are verified in QEMU. For physical PCs the drivers now prefer chipset HDA
over GPU HDMI audio, select Realtek/line-out codecs, perform the xHCI
BIOS handoff, scan all root ports for a HID keyboard, map 64-bit BARs
above 4 GiB uncached, and `tools/write_usb.py` + `docs/HARDWARE.md` cover
writing a bootable USB and the checklist for the inspected ASUS PRIME
H610M-K D4 (i3-12100F, RX 580, ALC897, Intel xHCI 7ae0). Physical
hardware is still untested.

Next steps:

- **x86_64 physical PCs**: boot the USB image on the ASUS PRIME H610M-K D4
  and at least one other machine (Intel + AMD GPUs, legacy BIOS and
  UEFI); record results in `docs/HARDWARE.md`. The 1024x768x32 fallback
  is implemented (GRUB/BIOS stage2/kernel adaptive desktop).
- **aarch64 physical boards**: add UEFI/ACPI discovery (read MCFG/ECAM and
  device paths instead of the hard-coded QEMU virt ECAM window), test on a
  Raspberry Pi 4 or an ARM server with EDK2 UEFI, add an Intel HDA driver
  for ARM boards alongside virtio-snd, and handle USB hotplug/ports
  behind hubs.
- **Audio/USB depth**: audio capture/volume controls, HDA interrupt-driven
  streams, xHCI event interrupts, USB hubs/mice, x86_64 mass storage (the
  aarch64 driver reads a raw-sector USB mass-storage dongle token); xHCI
  root-port keyboard hotplug polling is implemented on x86_64.
- **Storage**: AHCI/NVMe disk support and a hardware test matrix in
  `docs/HARDWARE.md` once results exist.

Acceptance: a reproducible boot + keyboard + audio demo on at least two
physical machines, with logs/photos linked from the issue.

## 3. Linux and Windows compatibility

Status: Linux profile runs one static/dynamic ELF process at a time with
a writable ramfs, explicit directories, pipes, dup/fcntl, ftruncate,
getdents64, rename/unlink/mkdir/stat/access and nanosleep (fixture
`/fs.elf`), and runs a real musl libc static-PIE binary (`/musl.elf`:
stdio, malloc, file I/O, unlink); Windows profile loads PE32+ EXEs/DLLs
with ordinal imports, forwarded exports, real `WndProc` dispatch, ANSI/GDI
window calls and heap/file/command-line APIs, and runs a real compiled
Win32 PE (`realwin.exe`, zig cc/mingw-w64, 22 imports, message loop,
WndProc, TextOutA, exits 7) with SSE/SSE2 enabled for ring-3 code. v0.26
adds DLL `DllMain` (`DLL_PROCESS_ATTACH`) execution, dynamic loading of the
real compiled `realwin_dll.dll` via `LoadLibraryA`/`GetProcAddress`, and
in-memory registry APIs (`RegCreateKeyExA`/`RegOpenKeyExA`/`RegSetValueExA`/
`RegQueryValueExA`/`RegCloseKey`).

Next steps:

- **Linux**: process creation (`fork`/`clone`/`execve`/`wait4`), signals,
  sockets/eventfd/timerfd, `statx`, then run real binaries (busybox,
  tinycc, simple CLI tools) in CI.
- **Dynamic linking**: symbol versions, lazy binding/`dlopen`, TLS surplus,
  `DT_TEXTREL` handling.
- **Windows**: TEB/GS TLS and TLS callbacks, `DllMain` detach, disk-backed
  registry/file I/O, more `kernel32`/`user32`/`gdi32` calls (timers, common
  controls, GDI drawing), multiple concurrent apps, and real small Win32
  EXEs with UCRT/msvcrt.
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
