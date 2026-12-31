# ParsaLang v0.26.0

Deeper real-application compatibility and the remaining M26–M30 follow-ups
on top of v0.25.0.

## Highlights

- **M26 Windows profile — DllMain, real DLL loading, registry**:
  - PE DLL entry points now run with `DLL_PROCESS_ATTACH` (a ring-3
    trampoline for initial loads and a callback-return path for dynamic
    loads); `parsa_ui.dll` and `winlib.dll` go through it.
  - `LoadLibraryA` loads the checked-in real compiled `realwin_dll.dll`
    (zig cc / mingw-w64 headers, real `DllMain` + two exports) and runs
    its `DllMain` before returning the base; `realwin.exe` calls its
    exports via `GetProcAddress` (`real_dll_value` = 0x5A, `real_dll_add`
    = 5).
  - Registry APIs: `RegCreateKeyExA`, `RegOpenKeyExA`, `RegSetValueExA`,
    `RegQueryValueExA`, `RegCloseKey` (ADVAPI32) backed by a per-process
    in-memory key/value store; `realwin.exe` writes and reads back
    `HKCU\Software\ParsaOS\Demo`.
  - Fixed Win32 x64 stack arguments: 32-bit `int`/`DWORD` stack params
    (`CreateWindowExA/W` x/y/w/h, `TextOutA/W` length, `RegSetValueExA`
    size) are truncated to 32 bits instead of reading stale high halves
    from the 8-byte stack slot.
- **M27 printing and USB dongle**:
  - PDF output now has an invisible selectable text layer (`3 Tr`,
    Helvetica, WinAnsi) for Latin lines and titles; the visible page is
    still the 612x792 RGB image with shaped Persian RTL text.
  - USB dongle transport on aarch64: the xHCI driver configures bulk
    endpoints for a USB mass-storage device and reads LBA 0 with a BOT
    CBW + SCSI `READ(10)` + CSW (after a `TEST UNIT READY`), exposing the
    signed `PARSADONGLE1` token to the new `dongle usb` shell command.
    `make test-m27` boots with `qemu-xhci` + `usb-storage` and verifies
    the USB token license.
- **M28 network**:
  - DHCPv4 client (`dhcp` shell command): DISCOVER/OFFER/REQUEST/ACK,
    dynamic IP/prefix/gateway/DNS/lease applied to the stack, verified in
    `test-m28` against QEMU user-net (10.0.2.15/24, gateway 10.0.2.2,
    DNS 10.0.2.3, 86400 s lease).
  - TCP state moved to a connection table (multiple simultaneous sockets
    supported; `netstat` shows active connections).
- **M29 real-hardware follow-up**:
  - Adaptive x86_64 desktop logical size: 1024x768 fallback when no
    1280x720+ framebuffer exists (GRUB `gfxmode`/`gfxpayload` include
    1024x768x32; BIOS stage2 accepts >=1024 wide, >=720 tall and prefers
    1280x720; kernel accepts 1024x768x32).
  - xHCI USB root-port hotplug: when no keyboard is present at boot the
    driver polls every 500 ms and enumerates a keyboard attached later;
    `test-usb` now boots without a keyboard and hot-attaches `usb-kbd`
    through QMP before typing.
- **M30 App Store and updates**:
  - Stacked signed updates with multi-step rollback: `update apply` can
    stack steps (per-step backup dirs + `state.<n>` files, up to 16),
    `update status` reports the stack depth and `update rollback` pops
    one step at a time. New signed `parsaos-0.24.pupd` fixture; `test-m30`
    applies 0.23 then 0.24, reboots and rolls back twice (0.24 -> 0.23 ->
    0.22).
  - Remote catalog: `store sync <http://catalog-url>` fetches and
    validates a catalog into `/etc/store/catalog-remote.tsv`; entries may
    use `http://` package URLs, and `store install` downloads the `.deb`
    into the local cache and installs it. New `hello-remote.deb` fixture
    served by `test-m28` (`store sync`, `store install hello-remote`,
    then runs the installed ELF).

## Honest limits

- Windows: still no TLS directory/real TEB GS-based TLS, no `DllMain`
  detach, no registry persistence to disk, no multiple concurrent PE
  processes, and no real disk/registry hive I/O.
- Linux: still no fork/exec/wait4, signals or sockets.
- M27: physical printer driver is still absent (PDF is the print output);
  the USB dongle token is read from raw LBA 0 of a USB mass-storage
  device (not a custom HID/smartcard dongle protocol) and only on
  aarch64.
- M28: no HTTPS/TLS, no JavaScript, no CSS layout (only the HTML subset);
  the HTTP client still uses one connection at a time even though the TCP
  table supports multiple.
- M29: physical boot is still unverified (needs the user's PC); no USB
  hub support; no AHCI/NVMe; hotplug covers root-port keyboards only.
- M30: remote catalog sync is HTTP-only and does not download transitive
  dependencies automatically; rollback is bounded to 16 stacked updates.

---

# ParsaLang v0.25.0

Real-hardware preparation and real-application compatibility on top of
v0.24.0.

## Highlights

- **Real compiled Windows PE support** — `apps/hello-windows/realwin.c` is
  compiled by zig cc (x86_64-windows-gnu, mingw-w64 headers, no CRT) into a
  7.7 KB PE with 4 sections and 22 imports from KERNEL32/USER32/GDI32.
  ParsaOS runs its real Win32 message loop: `RegisterClassExA`,
  `CreateWindowExA`, `GetMessageA`, `TranslateMessage`, `DispatchMessageA`
  with a `WndProc` callback, `TextOutA` (new ANSI GDI path), `GetDC`/
  `ReleaseDC`, `VirtualAlloc`, `HeapAlloc`, `CreateFileA`/`WriteFile`,
  `GetModuleHandleA` and `ExitProcess(7)`. The kernel now enables SSE/SSE2
  (CR0/CR4) so compiled ring-3 code works.
- **Real musl libc Linux binary** — `apps/hello-linux/musl.elf` is a 38 KB
  real musl static-PIE aarch64 binary built by zig (`apps/hello-linux/musl.c`,
  `tools/build_musl_elf.sh`): musl startup, `printf`/`snprintf`, `malloc`,
  `fopen`/`fprintf`/`fgets`/`fclose`, `unlink` and `getpid` run on ParsaOS
  and exit 11 in `make test-elf`.
- **Physical-PC readiness (x86_64)**:
  - HDA ranks Intel/AMD chipset controllers above GPU HDMI/DP audio
    functions (a desktop enumerates the GPU function first), prefers
    Realtek codecs and line-out pins, enables HP-out drive, and aligns the
    sample buffer to 128 bytes.
  - xHCI performs the `USBLEGSUP` BIOS handoff, scans every root port and
    skips non-keyboard devices until a HID boot keyboard is found.
  - Both drivers map firmware 64-bit BARs above 4 GiB with uncached 2 MiB
    identity pages instead of forcing BARs below 4 GiB; GRUB also requests
    1920x1080/1600x900/1366x768 modes.
  - `tools/write_usb.py` lists removable USB disks and writes the
    isohybrid ISO/BIOS image with confirmation and read-back verification;
    `tools/hw_report.ps1` collects PC hardware facts; `docs/HARDWARE.md`
    records the test matrix, the inspected ASUS PRIME H610M-K D4 /
    i3-12100F / RX 580 / Realtek ALC897 / Intel xHCI 7ae0 machine and the
    physical boot checklist.
- **CI** — `realwin.exe` is exercised in `test-desktop`, `test-usb`,
  `test-bios`, `test-iso` and `test-iso-uefi`; `/musl.elf` is exercised in
  `test-elf`; the QMP connect race fix from v0.24.0 remains.

## Honest limits

- Physical hardware has still not been booted: the USB writer and checklist
  are ready for the user's PC, and QEMU verifies every driver path.
- No USB hub support, single HID boot keyboard, polled xHCI/HDA.
- Real Windows apps that depend on UCRT/msvcrt DLLs or TLS/DllMain are not
  supported yet; real Linux binaries needing fork/exec/signals/sockets are
  not supported yet.

---

# ParsaLang v0.24.0

Follow-up release focused on the remaining real-hardware paths and deeper
Linux/Windows application compatibility on top of v0.23.0.

## Highlights

- **x86_64 real-hardware audio (Intel HDA)** — `kernel/arch/x86_64/src/hda.rs`
  discovers the HDA PCI controller (BIOS BAR or self-assigned 0xFEBC0000),
  resets it, walks the codec node tree (AFG/DAC/pin), unmutes/maxes amps,
  configures a stereo S16 44.1 kHz output stream and plays a 440 Hz boot
  self-test through a 128-byte-aligned BDL. Verified by `make -C
  kernel/arch/x86_64 test-hda` (WAV frame count, peak and zero-crossing
  checks).
- **x86_64 xHCI USB keyboard** — `kernel/arch/x86_64/src/usb.rs` discovers
  the xHCI controller on PCI, sizes/assigns the 64-bit BAR, resets the
  port, addresses the device, reads descriptors, switches a HID keyboard
  to boot protocol, submits interrupt-IN TRBs and feeds decoded usages into
  the desktop key queue (PS/2 and USB both work). Verified by `make -C
  kernel/arch/x86_64 test-usb` with `qemu-xhci` + `usb-kbd` typing into
  the Win32 window.
- **UEFI PC boot path** — the GRUB multiboot ISO now loads `all_video` and
  sets `gfxmode`/`gfxpayload`, so it boots under OVMF/UEFI as well as BIOS;
  the kernel also falls back to its own Bochs VBE mode setup when firmware
  provides no multiboot framebuffer info. Verified by `make -C
  kernel/arch/x86_64 test-iso-uefi` (`docs/screenshot-m29-uefi.png`).
- **Deeper Windows PE compatibility** — ordinal imports, forwarded exports
  resolved at load time, real `WndProc` dispatch through a generated
  ring-3 callback-return stub (`DispatchMessageW` invokes the class
  WndProc with HWND/msg/wparam/lparam), `RegisterClassExA/W`,
  `CreateWindowExA`, `DefWindowProcA`, `GetModuleHandleA`,
  `LoadLibraryA/W`, `GetProcAddress`, `VirtualAlloc`/`VirtualFree`,
  `HeapAlloc`/`HeapFree`/`GetProcessHeap`, `CreateFileA/W`,
  `WriteFile`/`ReadFile`/`CloseHandle` (in-memory file store),
  `GetCommandLineA`, `GetModuleFileNameA`, `SetWindowTextA`, `MessageBoxA`,
  `lstrlenA`, `GetLastError`/`SetLastError` and process/thread IDs. New
  `winlib.dll` (named, ordinal-only and forwarded exports) and `winapp.exe`
  fixtures exercise them and exit 0.
- **Deeper Linux compatibility** — writable ramfs and a fuller fd layer:
  `openat` create/trunc/append/exclusive/directory, file and pipe
  read/write, `mkdirat`/`unlinkat`/`renameat`/`faccessat`/`newfstatat`/
  `getdents64`, `ftruncate`, `dup`/`dup3`, `fcntl`, `pipe2`, and
  busy-wait `nanosleep`/`clock_nanosleep`; ramfs now tracks explicit
  directories and deep paths, and terminated task stacks are reclaimed so
  repeated ELF runs do not leak or fragment physical frames. New
  freestanding fixture `apps/hello-linux/fs.c` -> `/fs.elf` verifies the
  whole surface in `make test-elf` and exits 9.
- **CI reliability** — required `build-test` check on `main`, Cargo
  registry/build caches, and the HDA/USB/BIOS/ISO/UEFI tests wired into
  both CI and the release workflow with log/screenshot artifacts.

## Release artifacts

Built by the `ParsaLang Release` workflow for tag `v0.24.0`:
`parsalang-v0.24.0-aarch64-kernel`, `parsalang-v0.24.0-x86_64-kernel`,
`parsalang-v0.24.0-x86_64-bios.img`, `parsalang-v0.24.0-x86_64.iso`,
serial logs (`-bios.log`, `-iso.log`, `-uefi.log`, `-hda.log`, `-usb.log`),
screenshots (`-screenshot-m26.png` ... `-screenshot-m29-uefi.png`,
`-screenshot-m30.png`) and `SHA256SUMS`.

## Honest limits

- HDA audio, xHCI USB and the BIOS/UEFI boot paths are verified against
  QEMU hardware models, not physical machines yet.
- Linux still runs one ELF process at a time (no fork/clone/execve/wait4,
  signals or sockets); Windows still lacks TLS, DllMain and multiple
  concurrent apps.
- Earlier v0.23.0 limits remain (no DHCP/TLS network, local App Store
  catalog, demo signing keys, raster PDF pages).

---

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
