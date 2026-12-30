# ParsaLang v0.23.0

ParsaLang is the public home of the **ParsaOS** desktop operating system
and its **ParsaLang** application language: a desktop OS built from
scratch in Rust, multi-architecture (aarch64 + x86_64) from day one, with
its own independent, zero-dependency programming language.

This is the first public release. It ships the system at version **0.22**
together with the signed **0.23** update bundle (`parsaos-0.23.pupd`), so
the update path itself is exercised: run `update apply
/var/cache/parsa/updates/parsaos-0.23.pupd` in the shell (or use
`update rollback` to go back).

## Highlights (milestones 26–30)

- **Realistic Windows profile (M26)** — x86_64 ring-3 user isolation with
  per-process page tables, GDT/TSS and a `syscall` trampoline; real PE32+
  DLL loading (base relocations, exports, imports), built-in Win32 API
  DLLs (`kernel32`/`user32`) and a Win32 window manager on the x86_64
  glass desktop (`wingui.exe`, `parsa_ui.dll`, `isolation.exe` fixtures).
- **Database, printing, dongle (M27)** — a native SQL engine (`db.rs`:
  CREATE/INSERT/SELECT/UPDATE/DELETE with WHERE/ORDER BY/LIMIT, Persian
  identifiers), ParsaFS persistence on virtio-blk, PDF 1.4 printing with
  shaped Persian RTL text (`print`), and an RSA-1024/SHA-256 signed
  software license dongle (`dongle`).
- **Network and browser (M28)** — a polled virtio-net-mmio driver and an
  IPv4 stack (ARP, ICMP, UDP, DNS, TCP, HTTP/1.0) with `ifconfig`/`ping`/
  `wget`/`browse`/`scroll`, plus a native HTML-subset browser window with
  Persian RTL layout and mouse-wheel scrolling.
- **Real-hardware path (M29)** — virtio-snd audio playback with a pure
  integer tone synthesizer (`sound`, `beep`), a PCIe ECAM + xHCI driver
  with a USB HID boot keyboard (`usb`), and bare-metal x86_64 boot: our
  own BIOS MBR + stage2 loader disk image (`parsaos-boot.img`) and a GRUB
  multiboot ISO (`parsaos.iso`), both handing over a 1280x720x32 VBE
  framebuffer through multiboot.
- **App Store and system updates (M30)** — a catalog-backed App Store
  (`store list/search/info/install/remove/open`) with a draggable GUI
  window and clickable Install/Remove buttons, plus signed `PARSAUPDATE1`
  system-update bundles (SHA-256 payload checksum + RSA-1024 signature),
  `update check/status/apply/rollback` with single-step rollback.
- **ParsaLang** — the language is an original, independent,
  zero-dependency implementation (no justOS-derived code). Full syntax
  reference: [`lang/SYNTAX.md`](../lang/SYNTAX.md) (English) and
  [`lang/SYNTAX.fa.md`](../lang/SYNTAX.fa.md) (فارسی).

Earlier milestones (1–25) cover the aarch64 kernel, MMU/scheduler,
framebuffer + Persian shaping, GUI/window manager, ramfs + ParsaFS,
ParsaLang interpreter + PBC1 bytecode compiler/VM, ELF/dynamic linking,
packages (deb/tar.gz/tar.xz/tar.zst), and the x86_64 kernel + desktop.

## Release artifacts

Built and attached by the `ParsaLang Release` workflow
(`.github/workflows/release.yml`) after the full test suite passes:

| Artifact | Description |
| --- | --- |
| `parsalang-v0.23.0-aarch64-kernel` | Raw aarch64 kernel ELF (QEMU `virt` machine) |
| `parsalang-v0.23.0-x86_64-kernel` | Raw x86_64 kernel ELF (multiboot/PVH) |
| `parsalang-v0.23.0-x86_64-bios.img` | Bootable BIOS disk image (own MBR + stage2 loader, VBE framebuffer) |
| `parsalang-v0.23.0-x86_64.iso` | Bootable GRUB multiboot ISO (same kernel) |
| `parsalang-v0.23.0-*.log` | Serial logs from the bare-metal BIOS and ISO boot tests |
| `parsalang-v0.23.0-screenshot-*.png` | Screenshots captured by the test drivers (M26–M30) |
| `SHA256SUMS` | Checksums of all artifacts |

## Running the release artifacts

ARM64 (full desktop: shell, GUI, packages, App Store, updates, audio, USB):

```sh
qemu-system-aarch64 -machine virt -cpu cortex-a72 -m 512M \
  -device ramfb -device virtio-keyboard-device -device virtio-tablet-device \
  -serial mon:stdio -kernel parsalang-v0.23.0-aarch64-kernel
```

x86_64 desktop (with the bare-metal disk image):

```sh
qemu-system-x86_64 -m 512M -vga std -drive format=raw,file=parsalang-v0.23.0-x86_64-bios.img
```

or with the ISO:

```sh
qemu-system-x86_64 -m 512M -vga std -cdrom parsalang-v0.23.0-x86_64.iso
```

The aarch64 image also accepts `-device qemu-xhci -device usb-kbd` (USB
keyboard), `-audiodev wav,id=snd0,path=out.wav -device
virtio-sound-device,audiodev=snd0 -global virtio-mmio.force-legacy=false`
(audio) and `-netdev user,id=n0 -device virtio-net-device,netdev=n0`
(network).

## Verification

- `ParsaLang CI` (`.github/workflows/m24-package.yml`) runs on every push
  and PR: ParsaLang `cargo test`, host tests (`test-pkg-host`,
  `test-m27-host`, `test-m28-host`, `test-m29-host`, `test-m30-host`),
  all aarch64 QEMU tests (`test`, `test-shell`, `test-gui`, `test-file`,
  `test-elf`, `test-dyn`, `test-pkg`, `test-m27`, `test-m28`, `test-m29`,
  `test-m30`) and all x86_64 QEMU tests (`test`, `test-desktop`,
  `test-bios`, `test-iso`).
- This release was published only after the same suite passed in the
  release workflow on the tagged commit.

## Honest limits

- Real hardware has not been tested on physical machines: audio/USB/boot
  are verified in QEMU (virtio-snd, qemu-xhci + usb-kbd, SeaBIOS/GRUB).
- Linux compatibility is a single-process syscall/ELF profile (no
  fork/clone/execve/wait4 yet); Windows compatibility covers the built-in
  Win32 surface and PE32+ loading, not arbitrary Win32 applications.
- Network stack: static IPv4 (no DHCP), single TCP connection, no IPv6 or
  TLS/HTTPS.
- App Store packages are local ramfs files (no online repository); the
  update signing key is a public demo key; rollback is single-step.
- PDF output is raster pages; no physical printer driver.
- The demo dongle and update keys are test material, not production keys.

## License

GPL-3.0-or-later — see [`LICENSE`](../LICENSE). Attribution for
justOS-derived OS components (RTL shaping, Persian keymap data, desktop
design tokens) is in [`NOTICE.md`](../NOTICE.md); the ParsaLang language
itself is original and independent.
